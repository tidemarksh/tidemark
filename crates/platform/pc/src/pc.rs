//! The q35 machine: the chipset (MCH and the ICH9's LPC bridge and power management),
//! the 8259s, the 8254, the HPET, the keyboard controller, the CMOS RTC, COM1, the local APICs and the I/O APIC, PCI (port and
//! PCI Express configuration access) with a virtio disk, fw_cfg and the firmware's flash. `Pc` is the machine side of
//! `tm_isa_x86_64::Platform`. The local APICs are per vCPU; a vCPU reaches the machine through its port in `tm-vmm`.
//!
//! The machine starts either with firmware (the first processor at the reset vector, the firmware finds the machine
//! through fw_cfg) or without (a kernel started directly: the chipset as the firmware would leave it, the ACPI tables
//! in memory; see `boot.rs`).

use std::sync::Arc;

mod state;
pub use state::{STATE_FORMAT, SavedState};

use crate::acpi;
use crate::apic::{IOAPIC_BASE, Ioapic, LAPIC_BASE, Lapics};
use crate::cpuid::{self, TSC_HZ};
use crate::flash::Flash;
use crate::fw_cfg::{self, Content, DmaMem, FwCfg};
use crate::hpet::{HPET_BASE, HPET_SIZE, Hpet};
use crate::kbc::{Kbc, KbcRequest};
use crate::layout::{Layout, PCIEXBAR_BASE, PM_BASE};
use crate::pic::Pics;
use crate::pit::Pit;
use crate::q35::{Lpc, Mch, PM_SIZE, Pm, PmRequest};
use crate::smbios;
use tm_devices::ahci::Ahci;
use tm_devices::rtc::Rtc;
use tm_devices::uart::Uart;
use tm_devices::vga::StdVga;
use tm_devices::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioNet, VirtioTablet};
use tm_devices::{Msi, Signal};
use tm_isa_x86_64::Platform;
use tm_isa_x86_64::sys::msr;
use tm_memory::{PhysMem, Region};

pub const COM1: u16 = 0x3f8;
pub const COM1_IRQ: u8 = 4;
/// The firmware's debug console (EDK2's `PlatformDebugLibIoPort`): bytes written are its log.
pub const DEBUG_PORT: u16 = 0x402;
/// The flash's erase block (EDK2's `PcdOvmfFirmwareBlockSize`).
const FLASH_BLOCK: usize = 0x1000;

/// What the machine needs from where it runs (a browser Worker, a test program).
pub trait Host: Send {
    /// A monotonic clock (ns), callable from any thread (the time-stamp counter is read without the machine).
    fn clock(&self) -> Arc<dyn Fn() -> u64 + Send + Sync>;
    /// wall-clock time (ns since 1970)
    fn wall_ns(&mut self) -> u64;
    fn console_out(&mut self, b: &[u8]);
    /// console input available now (does not block)
    fn console_in(&mut self, buf: &mut [u8]) -> usize;
    fn random(&mut self) -> u64;
    /// The firmware's debug log (port 0x402), a line at a time.
    fn firmware_log(&mut self, _line: &str) {}
}

impl Msi for Lapics {
    fn msi(&mut self, addr: u32, data: u32) {
        Lapics::msi(self, addr, data)
    }
}

/// A disk of the machine: its size, and whether the guest may only read it.
#[derive(Clone, Copy, Debug)]
pub struct DiskSpec {
    pub bytes: u64,
    pub read_only: bool,
    /// the cloud-init seed (its own PCI slot, never booted from)
    pub seed: bool,
}

/// Where each kind of device sits on PCI bus 0, as Proxmox VE fixes them (qemu-server's `PCI.pm`), so that adding
/// one device never moves another.
pub mod slot {
    pub const VGA: u32 = 0x02;
    pub const TABLET: u32 = 0x03;
    /// the virtio console (Proxmox's slot for its virtio-serial device, `qga0`)
    pub const CONSOLE: u32 = 0x08;
    pub const DISK0: u32 = 0x0a;
    pub const MAX_DISKS: usize = 6;
    pub const SEED: u32 = 0x10;
    pub const NIC0: u32 = 0x12;
    pub const MAX_NICS: usize = 8;
}

/// The PCI device number of disk `k`: the seed's own, or the next of the disks'.
fn disk_slot(disks: &[DiskSpec], k: usize) -> u32 {
    if disks[k].seed {
        return slot::SEED;
    }
    slot::DISK0 + disks[..k].iter().filter(|d| !d.seed).count() as u32
}

/// Where a device's registers are before the firmware places them (a kernel started directly finds them there).
fn default_bar(dev: u32) -> u64 {
    tm_devices::virtio::BAR0_DEFAULT + dev as u64 * tm_devices::virtio::BAR_SIZE
}
const AHCI_BAR_DEFAULT: u64 = 0xc0f0_0000;
const VGA_MMIO_DEFAULT: u64 = 0xc0f0_1000;
const VGA_FB_DEFAULT: u64 = 0xc100_0000;

#[derive(Clone, Copy)]
enum PciDevice {
    Disk(usize),
    Nic(usize),
    Vga,
    Gpu,
    Tablet,
    Console,
}

/// The machine's display device, at the display's PCI slot (Proxmox's `vga`: `std` or `virtio`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenDevice {
    /// the standard VGA (the frame buffer in the store's VRAM)
    Vga,
    /// a virtio GPU in 2D (the resources in the module's own memory)
    VirtioGpu,
    /// a virtio GPU with 3D (VirGL: the guest's OpenGL rendered by the GPU worker), Proxmox's `virtio-gl`
    VirglGpu,
}

/// What the display shows, for the page.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    /// bytes from one line to the next
    pub stride: u32,
    /// the host address of the first shown pixel
    pub at: u64,
    /// the screen is on the GPU worker's canvas (a VirGL GPU showing one of the renderer's resources): no pixels here
    pub on_gpu: bool,
}

/// What the firmware tries to boot from, in order (the fw_cfg `bootorder`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootKind {
    Disk,
    Cdrom,
    Network,
}

/// What the user gives the guest through the machine's firmware interfaces, as QEMU's `-fw_cfg name=…` and
/// `-smbios type=11,value=…` do: fw_cfg files (Ignition, systemd's credentials read
/// them) and SMBIOS OEM strings (systemd's credentials). Tidemark does not look into them.
#[derive(Clone, Default)]
pub struct GuestData {
    pub fw_cfg: Vec<(String, Vec<u8>)>,
    pub oem_strings: Vec<String>,
}

/// A network card of the machine: its MAC address, and what tells the host the guest sent frames.
#[derive(Clone)]
pub struct NicSpec {
    pub mac: [u8; 6],
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

/// What the guest asked of the machine as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerRequest {
    Off,
    Reset,
}

/// The firmware the machine starts with: its code (read-only memory, placed in the guest's memory by the caller)
/// and its variable store (flash).
pub struct Firmware {
    pub vars: Vec<u8>,
    pub boot_order: Vec<BootKind>,
}

pub struct Pc {
    pub host: Box<dyn Host>,
    pub mem: PhysMem,
    pub layout: Layout,
    cpus: usize,
    /// the machine's UUID (SMBIOS)
    uuid: [u8; 16],
    /// the user's SMBIOS OEM strings
    oem_strings: Vec<String>,
    pub lapic: Lapics,
    pub ioapic: Ioapic,
    pub pics: Pics,
    pub pit: Pit,
    pub hpet: Hpet,
    pub kbc: Kbc,
    pub uart: Uart,
    pub rtc: Rtc,
    pub mch: Mch,
    pub lpc: Lpc,
    pub pm: Pm,
    pub fw_cfg: FwCfg,
    /// the firmware's variable store (none when a kernel is started directly)
    pub flash: Option<Flash>,
    /// the disks, at PCI 00:01.0, 00:02.0, ...; their requests are run by the thread that serves them (see
    /// `tm_devices::virtio`)
    pub blk: Vec<VirtioBlk>,
    /// the PCI device number of each disk
    disk_slots: Vec<u32>,
    /// the network cards, at the PCI devices after the disks
    pub nics: Vec<VirtioNet>,
    /// the SATA controller and its CD/DVD drives, at 00:1f.2
    pub ahci: Ahci,
    /// the display (the standard VGA), if the machine has a screen and chose it
    pub vga: Option<StdVga>,
    /// the display (a virtio GPU), if the machine has a screen and chose it
    pub gpu: Option<VirtioGpu>,
    /// the pointer of a machine with a screen: a virtio tablet (the PS/2 mouse while the guest does not use it)
    pub tablet: Option<VirtioTablet>,
    /// the console with a size (the guest's `hvc0`): the terminal's keys go to it once the guest's driver is ready
    pub console: VirtioConsole,
    pci_addr: u32,
    reset_control: u8,
    port92: u8,
    debug_line: Vec<u8>,
    /// guest time (ns since boot)
    pub now: u64,
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub boot_host_ns: u64,
    pub power: Option<PowerRequest>,
    /// ports the guest touched that the machine does not have
    pub unknown_ports: Vec<u16>,
    /// the machine's state was saved (Suspend): nothing from outside changes it any more (input, frames, timers)
    pub frozen: bool,
}

/// Guest memory for fw_cfg's DMA.
struct Dma<'a>(&'a PhysMem);

impl DmaMem for Dma<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        self.0.read(addr, out).is_ok()
    }
    fn write(&mut self, addr: u64, data: &[u8]) -> bool {
        self.0.write(addr, data).is_ok()
    }
}

impl Pc {
    /// The machine with `cpus` processors and memory laid out as `layout`, identified by `uuid`, with `disks`
    /// (whose devices raise `signal` when the guest has requests) and network cards, started with `firmware` (its
    /// code must already be in `mem`, at `layout.code_base()`) or without (a kernel started directly).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: Box<dyn Host>,
        mem: PhysMem,
        layout: Layout,
        cpus: usize,
        uuid: [u8; 16],
        disks: &[DiskSpec],
        cds: &[Option<u64>],
        signal: Arc<Signal>,
        nics: &[NicSpec],
        guest: GuestData,
        firmware: Option<Firmware>,
        screen: Option<ScreenDevice>,
    ) -> Pc {
        let clock = host.clock();
        let boot_host_ns = clock();
        let mut pc = Pc {
            clock,
            host,
            mem,
            layout,
            cpus,
            uuid,
            oem_strings: guest.oem_strings.clone(),
            lapic: Lapics::new(cpus),
            ioapic: Ioapic::new(),
            pics: Pics::new(),
            pit: Pit::new(),
            hpet: Hpet::new(),
            kbc: Kbc::new(),
            uart: Uart::new(),
            rtc: Rtc::new(),
            mch: Mch::new(),
            lpc: Lpc::new(),
            pm: Pm::new(),
            fw_cfg: FwCfg::new(),
            flash: None,
            blk: disks
                .iter()
                .enumerate()
                .map(|(k, d)| {
                    VirtioBlk::new(
                        d.bytes,
                        signal.clone(),
                        default_bar(disk_slot(disks, k)),
                        d.read_only,
                    )
                })
                .collect(),
            disk_slots: (0..disks.len()).map(|k| disk_slot(disks, k)).collect(),
            nics: nics
                .iter()
                .take(slot::MAX_NICS)
                .enumerate()
                .map(|(k, n)| {
                    VirtioNet::new(n.mac, default_bar(slot::NIC0 + k as u32), n.wake.clone())
                })
                .collect(),
            ahci: Ahci::new(cds, AHCI_BAR_DEFAULT, signal.clone()),
            vga: (screen == Some(ScreenDevice::Vga) && layout.vram > 0)
                .then(|| StdVga::new(layout.vram, VGA_FB_DEFAULT, VGA_MMIO_DEFAULT, 1280, 800)),
            gpu: matches!(
                screen,
                Some(ScreenDevice::VirtioGpu | ScreenDevice::VirglGpu)
            )
            .then(|| {
                VirtioGpu::new(
                    default_bar(slot::VGA),
                    1280,
                    800,
                    screen == Some(ScreenDevice::VirglGpu),
                )
            }),
            tablet: screen
                .is_some()
                .then(|| VirtioTablet::new(default_bar(slot::TABLET))),
            console: VirtioConsole::new(default_bar(slot::CONSOLE), 80, 24),
            pci_addr: 0,
            reset_control: 0,
            port92: 0,
            debug_line: Vec::new(),
            now: 0,
            boot_host_ns,
            power: None,
            unknown_ports: Vec::new(),
            frozen: false,
        };
        match firmware {
            Some(f) => {
                pc.flash = Some(Flash::new(layout.vars_base(), f.vars, FLASH_BLOCK));
                pc.fw_cfg_items();
                let order = pc.boot_order(&f.boot_order);
                pc.fw_cfg.file("bootorder", Content::Bytes(order));
            }
            None => {
                // as the firmware would leave the chipset
                pc.mch.set_pciexbar(PCIEXBAR_BASE);
                pc.lpc.set_pm_base(PM_BASE);
            }
        }
        // the user's fw_cfg files, after the machine's own (a name the machine uses stays the machine's)
        for (name, content) in guest.fw_cfg {
            if pc.fw_cfg.has_file(&name) {
                pc.host.firmware_log(&format!(
                    "fw_cfg: \"{name}\" is the machine's own file: the user's is not given"
                ));
                continue;
            }
            pc.fw_cfg.file(&name, Content::Bytes(content));
        }
        pc
    }

    fn fw_cfg_items(&mut self) {
        let tables = smbios::tables(&self.smbios());
        let f = &mut self.fw_cfg;
        f.set(fw_cfg::NB_CPUS, (self.cpus as u16).to_le_bytes().to_vec());
        f.set(fw_cfg::MAX_CPUS, (self.cpus as u16).to_le_bytes().to_vec());
        f.set(fw_cfg::RAM_SIZE, self.layout.ram.to_le_bytes().to_vec());
        let mut e820 = Vec::new();
        for (a, l, t) in self.layout.e820_for_firmware() {
            e820.extend_from_slice(&a.to_le_bytes());
            e820.extend_from_slice(&l.to_le_bytes());
            e820.extend_from_slice(&t.to_le_bytes());
        }
        f.file("etc/e820", Content::Bytes(e820));
        for name in [acpi::TABLES_FILE, acpi::RSDP_FILE, acpi::LOADER_FILE] {
            f.file(name, Content::Dynamic);
        }
        // (the firmware places the structures itself: the entry point's address is not used)
        f.file(
            smbios::ANCHOR_FILE,
            Content::Bytes(smbios::anchor(tables.len(), 0)),
        );
        f.file(smbios::TABLES_FILE, Content::Bytes(tables));
    }

    /// What the SMBIOS tables describe.
    pub fn smbios(&self) -> smbios::System {
        let [eax, _, _, edx] = cpuid::cpuid_n(1, 0, 0, true, self.cpus as u32);
        smbios::System {
            uuid: self.uuid,
            cpus: self.cpus,
            low: self.layout.low,
            high: self.layout.high,
            mhz: (TSC_HZ / 1_000_000) as u16,
            cpuid_1: (eax, edx),
            oem_strings: self.oem_strings.clone(),
        }
    }

    /// What the ACPI tables describe now.
    pub fn acpi_machine(&self) -> acpi::Machine {
        acpi::Machine {
            cpus: self.cpus,
            ioapic_id: self.ioapic.id() as u8,
            pm_base: self.lpc.pm_base().unwrap_or(PM_BASE),
            pciexbar: self.mch.pciexbar().map_or(PCIEXBAR_BASE, |w| w.0),
            low_mem: self.layout.low,
            high_mem_end: self.layout.high_end(),
            phys_bits: tm_isa_x86_64::paging::PHYS_BITS,
        }
    }

    /// Make the dynamic fw_cfg files (the ACPI tables, from the machine's state now).
    fn make_fw_cfg(fw: &mut FwCfg, m: &acpi::Machine, name: &str) {
        let _ = name;
        let t = acpi::build(m);
        fw.make(acpi::LOADER_FILE, t.loader());
        fw.make(acpi::RSDP_FILE, t.rsdp.clone());
        fw.make(acpi::TABLES_FILE, t.tables);
    }

    /// update the guest clock
    pub fn tick(&mut self) {
        self.now = (self.clock)() - self.boot_host_ns;
    }
    pub fn tsc_now(&self) -> u64 {
        (self.now as u128 * TSC_HZ as u128 / 1_000_000_000) as u64
    }

    /// Set ISA line `irq`: the 8259s, and the I/O APIC (line 0 is its pin 2).
    fn set_isa_irq(&mut self, irq: u8, level: bool) {
        self.pics.set_irq(irq, level);
        let pin = if irq == 0 { 2 } else { irq as usize };
        self.ioapic.set_line(pin, level, &mut self.lapic);
    }

    /// The level-triggered and level-held lines of the devices, to the interrupt controllers.
    fn update_irqs(&mut self) {
        let com = self.uart.irq();
        self.set_isa_irq(COM1_IRQ, com);
        let (k1, k12) = (self.kbc.irq1, self.kbc.irq12);
        self.set_isa_irq(1, k1);
        self.set_isa_irq(12, k12);
        let sci = self.pm.sci();
        self.set_isa_irq(9, sci);
        for v in std::mem::take(&mut self.lapic.cur().eoi_level) {
            self.ioapic.eoi(v, &mut self.lapic);
        }
        // the 8259s' interrupt wakes the first processor
        if self.pics.pending().is_some() && self.lapic.v[0].accepts_extint() {
            self.lapic.woken |= 1;
        }
    }

    /// Timers, console input, console output. Returns the guest time (ns) at which a timer next needs attention.
    pub fn poll(&mut self) -> Option<u64> {
        if self.frozen {
            return None;
        }
        self.tick();
        let mut buf = [0u8; 256];
        let n = self.host.console_in(&mut buf);
        if n > 0 {
            // (the firmware and the boot loader use the serial port; once the guest's virtio console runs, it)
            if self.console.in_use() {
                let Pc {
                    console,
                    mem,
                    lapic,
                    ..
                } = self;
                console.push_input(&buf[..n], mem, lapic);
            } else {
                self.uart.push_input(&buf[..n]);
            }
        }
        if !self.console.out.is_empty() {
            let o = std::mem::take(&mut self.console.out);
            self.host.console_out(&o);
        }
        // (a VirGL GPU: what the GPU worker finished is answered)
        let Pc {
            gpu, mem, lapic, ..
        } = self;
        if let Some(g) = gpu.as_mut() {
            g.poll(mem, lapic);
        }
        if !self.uart.out.is_empty() {
            let o = std::mem::take(&mut self.uart.out);
            self.host.console_out(&o);
        }
        let t = self.tsc_now();
        let mut next: Option<u64> = None;
        let mut sooner = |n: u64| next = Some(next.map_or(n, |m: u64| m.min(n)));
        for k in 0..self.lapic.v.len() {
            let nk = self.lapic.v[k].poll_timer(self.now, t);
            self.lapic.v[k].next_ns = nk.unwrap_or(u64::MAX);
            if let Some(n) = nk {
                sooner(n);
            }
            // (a timer that fired is an interrupt for that processor like any other)
            if self.lapic.v[k].pending().is_some() {
                self.lapic.woken |= 1 << k;
            }
        }
        // (with the HPET's legacy route, its timer 0 is line 0 instead of the 8254)
        if self.pit.take_irq0(self.now) && !self.hpet.legacy() {
            self.set_isa_irq(0, true);
            self.set_isa_irq(0, false);
        }
        if let Some(n) = self.pit.next_irq0(self.now) {
            sooner(n);
        }
        self.poll_hpet();
        if let Some(n) = self.hpet.next_event(self.now) {
            sooner(n);
        }
        self.update_irqs();
        next
    }

    /// The HPET's timers to their lines: the legacy route's pins 2 and 8 are ISA lines 0 and 8 (the 8259s too), the
    /// others I/O APIC pins only.
    fn poll_hpet(&mut self) {
        for l in self.hpet.poll(self.now) {
            let isa = match l.pin {
                2 if self.hpet.legacy() => Some(0),
                8 if self.hpet.legacy() => Some(8),
                _ => None,
            };
            let set = |pc: &mut Pc, high: bool| match isa {
                Some(irq) => pc.set_isa_irq(irq, high),
                None => pc.ioapic.set_line(l.pin, high, &mut pc.lapic),
            };
            set(self, l.high);
            if l.pulse {
                set(self, false);
            }
        }
    }

    /// A break on the serial line and then `key`, to the 16550 even when the terminal's keys go to the virtio console:
    /// a Magic SysRq request to the guest's serial console (for diagnosis).
    pub fn serial_sysrq(&mut self, key: u8) {
        self.uart.input_break();
        self.uart.push_input(&[key]);
        self.update_irqs();
    }

    /// The interrupt controllers, the serial port and the virtio devices' queues as they stand, for diagnosis.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for l in &self.lapic.v {
            s += &l.describe();
            s.push('\n');
        }
        s += &format!("woken {:#x}\n", self.lapic.woken);
        s += &self.ioapic.describe();
        s.push('\n');
        s += &self.pics.describe();
        s.push('\n');
        s += &self.uart.describe();
        s.push('\n');
        for (k, b) in self.blk.iter().enumerate() {
            s += &format!("blk {k}: {}\n", b.describe(&self.mem));
        }
        for (k, n) in self.nics.iter().enumerate() {
            s += &format!("net {k}: {}\n", n.describe(&self.mem));
        }
        s += &format!("console: {}\n", self.console.describe(&self.mem));
        s
    }

    /// The ACPI power button was pressed.
    pub fn power_button(&mut self) {
        if self.frozen {
            return;
        }
        self.pm.power_button();
        self.update_irqs();
    }

    fn unknown_port(&mut self, port: u16) {
        if !self.unknown_ports.contains(&port) && self.unknown_ports.len() < 64 {
            self.unknown_ports.push(port);
        }
    }

    /// The device at PCI device number `dev` of bus 0 (function 0).
    fn pci_device(&self, dev: u32) -> Option<PciDevice> {
        if dev == slot::VGA && self.vga.is_some() {
            return Some(PciDevice::Vga);
        }
        if dev == slot::VGA && self.gpu.is_some() {
            return Some(PciDevice::Gpu);
        }
        if dev == slot::TABLET && self.tablet.is_some() {
            return Some(PciDevice::Tablet);
        }
        if dev == slot::CONSOLE {
            return Some(PciDevice::Console);
        }
        if let Some(k) = self.disk_slots.iter().position(|&s| s == dev) {
            return Some(PciDevice::Disk(k));
        }
        let nic = dev.wrapping_sub(slot::NIC0) as usize;
        (nic < self.nics.len()).then_some(PciDevice::Nic(nic))
    }

    /// Put the display's frame buffer where the guest put its BAR (the store's bytes become RAM there), or take it
    /// away when the guest turned decoding off.
    fn place_frame_buffer(&mut self) {
        let Some(vga) = self.vga.as_mut() else { return };
        let Some(place) = vga.take_placement() else {
            return;
        };
        let offset = self.layout.vram_offset();
        match place {
            Some(at) => {
                let region = Region {
                    guest: at,
                    len: vga.vram(),
                    offset,
                };
                if !self.mem.map(region) {
                    self.host.firmware_log(&format!(
                        "display: the frame buffer cannot be placed at {at:#x}"
                    ));
                }
            }
            None => self.mem.unmap(offset),
        }
    }

    /// A disk request or a CD/DVD read waits to be taken by the thread that serves them.
    pub fn io_waiting(&self) -> bool {
        self.blk.iter().any(|b| b.has_requests(&self.mem)) || !self.ahci.reads_idle()
    }

    /// A key from the user: its scan code set 1 bytes for the PS/2 keyboard.
    /// False: the guest has not read the last key yet (offer this one again later).
    pub fn key(&mut self, bytes: &[u8]) -> bool {
        if self.frozen {
            return false;
        }
        let taken = self.kbc.key(bytes);
        self.update_irqs();
        taken
    }

    /// Motion of the user's captured pointer: the PS/2 mouse.
    pub fn mouse(&mut self, dx: i32, dy: i32, buttons: u32) {
        if self.frozen {
            return;
        }
        self.kbc.mouse_move(dx, dy, buttons);
        self.update_irqs();
    }

    /// The user's pointer at (x, y) in the screen's pixels, with these buttons: to the tablet, if the guest uses it.
    /// (While it does not, the page captures the pointer and sends its motion to the PS/2 mouse: [`Pc::mouse`].)
    pub fn pointer(&mut self, x: i32, y: i32, buttons: u32) {
        if self.frozen {
            return;
        }
        let (w, h) = self.screen().map_or((1024, 768), |s| (s.width, s.height));
        let Pc {
            tablet, mem, lapic, ..
        } = self;
        if let Some(t) = tablet.as_mut().filter(|t| t.in_use()) {
            t.pointer(
                x.max(0) as u32,
                y.max(0) as u32,
                (w, h),
                buttons,
                mem,
                lapic,
            );
        }
    }

    /// The wheel turned `steps` (positive: toward the user, as the page's wheel events count).
    pub fn wheel(&mut self, steps: i32) {
        if self.frozen {
            return;
        }
        let Pc {
            tablet, mem, lapic, ..
        } = self;
        if let Some(t) = tablet.as_mut().filter(|t| t.in_use()) {
            t.wheel(-steps, mem, lapic);
        }
    }

    /// The screen size the guest is told the screen prefers (it takes it when it next sets a mode).
    pub fn prefer_screen(&mut self, width: u32, height: u32) {
        if self.frozen {
            return;
        }
        if let Some(v) = self.vga.as_mut() {
            v.set_preferred(width, height);
        }
        let Pc { gpu, lapic, .. } = self;
        if let Some(g) = gpu.as_mut() {
            g.set_preferred(width, height, lapic);
        }
    }

    /// The terminal's size: the virtio console's (the guest resizes its `hvc0`).
    pub fn console_size(&mut self, cols: u16, rows: u16) {
        if self.frozen {
            return;
        }
        let Pc { console, lapic, .. } = self;
        console.resize(cols, rows, lapic);
    }

    /// What the display shows, if the guest shows something.
    pub fn screen(&self) -> Option<Shown> {
        if let Some(g) = self.gpu.as_ref() {
            if let Some((width, height)) = g.screen_3d() {
                return Some(Shown {
                    width,
                    height,
                    bpp: 32,
                    stride: width * 4,
                    at: 0,
                    on_gpu: true,
                });
            }
            let (width, height, stride, at) = g.screen()?;
            return Some(Shown {
                width,
                height,
                bpp: 32,
                stride,
                at: at as u64,
                on_gpu: false,
            });
        }
        let vga = self.vga.as_ref()?;
        let m = vga.mode()?;
        let at = self.mem.host_ptr() as u64 + self.layout.vram_offset() + m.offset as u64;
        Some(Shown {
            width: m.width,
            height: m.height,
            bpp: m.bpp,
            stride: m.stride,
            at,
            on_gpu: false,
        })
    }

    /// The firmware's boot order (the fw_cfg `bootorder`, OpenFirmware paths as QEMU writes them and OVMF's
    /// `QemuBootOrderLib` reads them): the disks (not the seed), the CD/DVD drives, the network cards.
    fn boot_order(&self, kinds: &[BootKind]) -> Vec<u8> {
        let mut paths = Vec::new();
        for kind in kinds {
            match kind {
                BootKind::Disk => {
                    for &s in self.disk_slots.iter().filter(|&&s| s != slot::SEED) {
                        paths.push(format!("/pci@i0cf8/scsi@{s:x}/disk@0,0"));
                    }
                }
                BootKind::Cdrom => {
                    for k in 0..self.ahci.drives() {
                        paths.push(format!("/pci@i0cf8/pci8086,2922@1f,2/drive@{k:x}/disk@0"));
                    }
                }
                BootKind::Network => {
                    for k in 0..self.nics.len() {
                        paths.push(format!(
                            "/pci@i0cf8/ethernet@{:x}/ethernet-phy@0",
                            slot::NIC0 + k as u32
                        ));
                    }
                }
            }
        }
        let mut out = paths.join("\n").into_bytes();
        out.push(0);
        out
    }

    /// A frame from the network for card `k`.
    pub fn nic_receive(&mut self, k: usize, frame: &[u8]) {
        if self.frozen {
            return;
        }
        let Pc {
            nics, mem, lapic, ..
        } = self;
        if let Some(n) = nics.get_mut(k) {
            n.receive(frame, mem, lapic);
        }
    }

    /// PCI configuration space of bus `bus`, device `dev`, function `func`: the dword at `reg` (aligned).
    fn cfg_read(&mut self, bus: u32, dev: u32, func: u32, reg: u32) -> u32 {
        match (bus, dev, func) {
            (0, 0, 0) => self.mch.cfg.read(reg),
            (0, 0x1f, 0) => self.lpc.cfg.read(reg),
            (0, 0x1f, 2) => {
                if reg < 0x100 {
                    self.ahci.cfg_read(reg & !3)
                } else {
                    0
                }
            }
            (0, d, 0) => match self.pci_device(d) {
                _ if reg >= 0x100 => 0,
                Some(PciDevice::Disk(k)) => self.blk[k].cfg_read(reg & !3),
                Some(PciDevice::Nic(k)) => self.nics[k].cfg_read(reg & !3),
                Some(PciDevice::Vga) => self.vga.as_ref().map_or(0, |v| v.cfg_read(reg & !3)),
                Some(PciDevice::Gpu) => self.gpu.as_ref().map_or(0, |g| g.cfg_read(reg & !3)),
                Some(PciDevice::Console) => self.console.cfg_read(reg & !3),
                Some(PciDevice::Tablet) => self.tablet.as_mut().map_or(0, |t| t.cfg_read(reg & !3)),
                None => u32::MAX,
            },
            _ => u32::MAX,
        }
    }
    fn cfg_write(&mut self, bus: u32, dev: u32, func: u32, reg: u32, size: u32, v: u32) {
        match (bus, dev, func) {
            (0, 0, 0) => self.mch.cfg.write(reg, size, v),
            (0, 0x1f, 0) => self.lpc.cfg.write(reg, size, v),
            (0, 0x1f, 2) if reg < 0x100 => self.ahci.cfg_write(reg, size, v),
            (0, d, 0) if reg < 0x100 => match self.pci_device(d) {
                Some(PciDevice::Disk(k)) => self.blk[k].cfg_write(reg, size, v),
                Some(PciDevice::Nic(k)) => self.nics[k].cfg_write(reg, size, v),
                Some(PciDevice::Vga) => {
                    if let Some(vga) = self.vga.as_mut() {
                        vga.cfg_write(reg, size, v);
                    }
                    self.place_frame_buffer();
                }
                Some(PciDevice::Gpu) => {
                    if let Some(g) = self.gpu.as_mut() {
                        g.cfg_write(reg, size, v);
                    }
                }
                Some(PciDevice::Console) => self.console.cfg_write(reg, size, v),
                Some(PciDevice::Tablet) => {
                    if let Some(t) = self.tablet.as_mut() {
                        t.cfg_write(reg, size, v);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }
    fn cfg_read_sized(&mut self, bus: u32, dev: u32, func: u32, reg: u32, size: u32) -> u32 {
        let v = self.cfg_read(bus, dev, func, reg & !3);
        let v = v >> ((reg & 3) * 8);
        if size >= 4 {
            v
        } else {
            v & ((1 << (8 * size)) - 1)
        }
    }

    /// Port access to configuration space (0xCF8 and 0xCFC..0xCFF).
    fn pci_port_read(&mut self, off: u32, size: u32) -> u32 {
        let a = self.pci_addr;
        if a & 0x8000_0000 == 0 {
            return u32::MAX >> (32 - 8 * size);
        }
        let reg = (a & 0xfc) + off;
        self.cfg_read_sized((a >> 16) & 0xff, (a >> 11) & 0x1f, (a >> 8) & 7, reg, size)
    }
    fn pci_port_write(&mut self, off: u32, size: u32, v: u32) {
        let a = self.pci_addr;
        if a & 0x8000_0000 == 0 {
            return;
        }
        let reg = (a & 0xfc) + off;
        self.cfg_write(
            (a >> 16) & 0xff,
            (a >> 11) & 0x1f,
            (a >> 8) & 7,
            reg,
            size,
            v,
        );
    }

    /// The PCI Express configuration window: (bus, device, function, register) of an address in it.
    fn ecam(&self, pa: u64) -> Option<(u32, u32, u32, u32)> {
        let (base, len) = self.mch.pciexbar()?;
        if !(base..base + len).contains(&pa) {
            return None;
        }
        let o = (pa - base) as u32;
        Some((o >> 20, (o >> 15) & 0x1f, (o >> 12) & 7, o & 0xfff))
    }

    fn debug_byte(&mut self, b: u8) {
        if b == b'\n' {
            let line = String::from_utf8_lossy(&self.debug_line)
                .trim_end()
                .to_string();
            self.debug_line.clear();
            self.host.firmware_log(&line);
        } else if self.debug_line.len() < 4096 {
            self.debug_line.push(b);
        }
    }
}

impl Platform for Pc {
    fn mmio_read(&mut self, pa: u64, size: u32) -> u64 {
        if (LAPIC_BASE..LAPIC_BASE + 0x1000).contains(&pa) {
            self.tick();
            let now = self.now;
            return self.lapic.cur().read((pa - LAPIC_BASE) as u32 & 0xff0, now) as u64;
        }
        if (IOAPIC_BASE..IOAPIC_BASE + 0x100).contains(&pa) {
            return self.ioapic.read(pa - IOAPIC_BASE) as u64;
        }
        if (HPET_BASE..HPET_BASE + HPET_SIZE).contains(&pa) {
            self.tick();
            return self.hpet.read(pa - HPET_BASE, size, self.now);
        }
        if let Some((bus, dev, func, reg)) = self.ecam(pa) {
            return self.cfg_read_sized(bus, dev, func, reg, size.min(4)) as u64;
        }
        if let Some(f) = &self.flash
            && f.contains(pa)
        {
            return f.read(pa, size);
        }
        for b in &mut self.blk {
            if let Some(v) = b.mmio_read(pa, size) {
                return v;
            }
        }
        for n in &mut self.nics {
            if let Some(v) = n.mmio_read(pa, size) {
                return v;
            }
        }
        if let Some(v) = self.ahci.mmio_read(pa, size) {
            return v;
        }
        if let Some(v) = self.vga.as_mut().and_then(|g| g.mmio_read(pa, size)) {
            return v;
        }
        if let Some(v) = self.tablet.as_mut().and_then(|t| t.mmio_read(pa, size)) {
            return v;
        }
        if let Some(v) = self.gpu.as_mut().and_then(|g| g.mmio_read(pa, size)) {
            return v;
        }
        if let Some(v) = self.console.mmio_read(pa, size) {
            return v;
        }
        u64::MAX >> (64 - 8 * size)
    }
    fn mmio_write(&mut self, pa: u64, size: u32, v: u64) {
        if (LAPIC_BASE..LAPIC_BASE + 0x1000).contains(&pa) {
            self.tick();
            let now = self.now;
            self.lapic
                .cur()
                .write((pa - LAPIC_BASE) as u32 & 0xff0, v as u32, now);
            if !self.lapic.cur().out.is_empty() {
                self.lapic.route();
            }
            for v in std::mem::take(&mut self.lapic.cur().eoi_level) {
                self.ioapic.eoi(v, &mut self.lapic);
            }
            return;
        }
        if (IOAPIC_BASE..IOAPIC_BASE + 0x100).contains(&pa) {
            self.ioapic
                .write(pa - IOAPIC_BASE, v as u32, &mut self.lapic);
            return;
        }
        if (HPET_BASE..HPET_BASE + HPET_SIZE).contains(&pa) {
            self.tick();
            self.hpet.write(pa - HPET_BASE, size, v, self.now);
            self.poll_hpet();
            return;
        }
        if let Some((bus, dev, func, reg)) = self.ecam(pa) {
            self.cfg_write(bus, dev, func, reg, size.min(4), v as u32);
            return;
        }
        if let Some(f) = &mut self.flash
            && f.contains(pa)
        {
            f.write(pa, size, v);
            return;
        }
        for b in &mut self.blk {
            if b.mmio_write(pa, size, v, &mut self.lapic) {
                return;
            }
        }
        for n in &mut self.nics {
            if n.mmio_write(pa, size, v, &self.mem, &mut self.lapic) {
                return;
            }
        }
        if self
            .ahci
            .mmio_write(pa, size, v, &self.mem, &mut self.lapic)
        {
            return;
        }
        if let Some(g) = self.vga.as_mut()
            && g.mmio_write(pa, size, v)
        {
            return;
        }
        if let Some(t) = self.tablet.as_mut()
            && t.mmio_write(pa, size, v, &self.mem, &mut self.lapic)
        {
            return;
        }
        if let Some(g) = self.gpu.as_mut()
            && g.mmio_write(pa, size, v, &self.mem, &mut self.lapic)
        {
            return;
        }
        self.console
            .mmio_write(pa, size, v, &self.mem, &mut self.lapic);
    }
    fn io_in(&mut self, port: u16, size: u32) -> u32 {
        if let Some(pm) = self.lpc.pm_base()
            && (pm..pm + PM_SIZE).contains(&port)
        {
            self.tick();
            return self.pm.read(port - pm, size, self.now);
        }
        let byte = |v: u8| v as u32;
        match port {
            COM1..=0x3ff => {
                let v = self.uart.read(port - COM1) as u32;
                self.update_irqs();
                v
            }
            0x20 | 0x21 | 0xa0 | 0xa1 | 0x4d0 | 0x4d1 => byte(self.pics.read(port)),
            0x40..=0x43 => {
                self.tick();
                byte(self.pit.read(port, self.now))
            }
            0x61 => {
                self.tick();
                byte(self.pit.read_port_b(self.now))
            }
            0x60 | 0x64 => {
                let v = self.kbc.read(port) as u32;
                // reading the data lowers the lines; they rise again for the next byte (as QEMU's ps2_read_data):
                // the edge-triggered interrupts of an operating system's driver see one rise per byte
                if port == 0x60 {
                    self.set_isa_irq(1, false);
                    self.set_isa_irq(12, false);
                }
                self.update_irqs();
                v
            }
            0x70 | 0x71 => {
                let unix = self.host.wall_ns() / 1_000_000_000;
                self.rtc.read(port, unix) as u32
            }
            0x92 => byte(self.port92 | 0x02),
            DEBUG_PORT => 0xe9,
            fw_cfg::PORT_SELECTOR => self.fw_cfg.selected() as u32,
            fw_cfg::PORT_DATA => {
                let mut v = 0u32;
                for k in 0..size {
                    v |= (self.fw_cfg.read_data() as u32) << (8 * k);
                }
                v
            }
            // (the DMA interface's signature, "QEMU CFG" big-endian, at 0x514)
            0x514 => u32::from_be_bytes(*b"QEMU"),
            0x518 => u32::from_be_bytes(*b" CFG"),
            0xcf8 => self.pci_addr,
            0xcf9 => byte(self.reset_control),
            0xcfc..=0xcff => self.pci_port_read((port - 0xcfc) as u32, size),
            0x1ce..=0x1d0 | 0x3c0..=0x3df if self.vga.is_some() => {
                self.vga.as_mut().unwrap().io_in(port).unwrap_or(u32::MAX)
            }
            _ => {
                self.unknown_port(port);
                u32::MAX >> (32 - 8 * size)
            }
        }
    }
    fn io_out(&mut self, port: u16, size: u32, v: u32) {
        if let Some(pm) = self.lpc.pm_base()
            && (pm..pm + PM_SIZE).contains(&port)
        {
            if self.pm.write(port - pm, size, v) == Some(PmRequest::PowerOff) {
                self.power = Some(PowerRequest::Off);
            }
            self.update_irqs();
            return;
        }
        match port {
            COM1..=0x3ff => {
                self.uart.write(port - COM1, v as u8);
                self.update_irqs();
            }
            0x20 | 0x21 | 0xa0 | 0xa1 | 0x4d0 | 0x4d1 => {
                self.pics.write(port, v as u8);
                self.update_irqs();
            }
            0x40..=0x43 => {
                self.tick();
                self.pit.write(port, v as u8, self.now);
            }
            0x61 => {
                self.tick();
                self.pit.write_port_b(v as u8, self.now);
            }
            0x60 | 0x64 => {
                if self.kbc.write(port, v as u8) == Some(KbcRequest::Reset) {
                    self.power = Some(PowerRequest::Reset);
                }
                self.update_irqs();
            }
            0x70 | 0x71 => self.rtc.write(port, v as u8),
            0x80 => {}
            0x92 => {
                // bit 0: fast reset; bit 1: A20 (always on here)
                if v & 1 != 0 && self.port92 & 1 == 0 {
                    self.power = Some(PowerRequest::Reset);
                }
                self.port92 = v as u8 & 1;
            }
            DEBUG_PORT => {
                for k in 0..size {
                    self.debug_byte((v >> (8 * k)) as u8);
                }
            }
            fw_cfg::PORT_SELECTOR => {
                let item = v as u16;
                let m = self.acpi_machine();
                for name in self.fw_cfg.to_make(item) {
                    Self::make_fw_cfg(&mut self.fw_cfg, &m, &name);
                }
                self.fw_cfg.select(item);
            }
            0x514 | 0x518 => {
                if let Some(addr) = self.fw_cfg.dma_port(port == 0x518, v) {
                    let m = self.acpi_machine();
                    let Pc { fw_cfg, mem, .. } = self;
                    fw_cfg.dma(addr, &mut Dma(mem), &mut |f, name| {
                        Self::make_fw_cfg(f, &m, name)
                    });
                }
            }
            0xcf8 if size == 4 => self.pci_addr = v,
            0xcf8 => {}
            0xcf9 => {
                // reset control: a reset when RST_CPU (bit 2) goes from 0 to 1
                if v & 4 != 0 && self.reset_control & 4 == 0 {
                    self.power = Some(PowerRequest::Reset);
                }
                self.reset_control = v as u8 & 0x0e;
            }
            0xcfa | 0xcfb => {}
            0xcfc..=0xcff => self.pci_port_write((port - 0xcfc) as u32, size, v),
            0x1ce..=0x1d0 | 0x3c0..=0x3df if self.vga.is_some() => {
                self.vga.as_mut().unwrap().io_out(port, v);
            }
            _ => self.unknown_port(port),
        }
    }
    fn tsc(&mut self) -> u64 {
        self.tick();
        self.tsc_now()
    }
    fn msr_read(&mut self, m: u32) -> Option<u64> {
        match m {
            msr::APIC_BASE => Some(self.lapic.cur().base_msr),
            msr::TSC_DEADLINE => Some(self.lapic.cur().tsc_deadline),
            _ => None,
        }
    }
    fn msr_write(&mut self, m: u32, v: u64) -> Option<()> {
        match m {
            msr::APIC_BASE => {
                // the base stays at the default address; EN and the x2APIC bit (not offered) are what changes
                let bsp = self.lapic.cur().base_msr & (1 << 8);
                self.lapic.cur().base_msr = LAPIC_BASE | (v & (1 << 11)) | bsp;
                Some(())
            }
            msr::TSC_DEADLINE => {
                self.lapic.cur().set_deadline(v);
                Some(())
            }
            _ => None,
        }
    }
    fn cr8_read(&mut self) -> u64 {
        (self.lapic.cur().tpr >> 4) as u64
    }
    fn cr8_write(&mut self, v: u64) {
        self.lapic.cur().tpr = ((v & 0xf) << 4) as u32;
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        let apic_enabled = self.lapic.cur().base_msr & (1 << 11) != 0;
        let (id, n) = (self.lapic.cur().id, self.lapic.v.len() as u32);
        cpuid::cpuid_n(leaf, subleaf, id, apic_enabled, n)
    }
    fn random(&mut self) -> u64 {
        self.host.random()
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        if let Some(v) = self.lapic.cur().pending() {
            return Some(v);
        }
        // the 8259s, through LINT0 of the first processor
        if self.lapic.cur == 0 && self.lapic.v[0].accepts_extint() {
            return self.pics.pending();
        }
        None
    }
    fn acknowledge_interrupt(&mut self, v: u8) {
        if self.lapic.cur().pending() == Some(v) {
            self.lapic.cur().ack(v);
        } else if self.lapic.cur == 0 && self.lapic.v[0].accepts_extint() {
            self.pics.acknowledge();
            self.update_irqs();
        }
    }
}
