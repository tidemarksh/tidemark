//! The RISC-V machine: QEMU's `virt` board (`docs/system/riscv/virt.rst` in QEMU; the same physical address map), as
//! Linux and EDK2's RiscVVirt know it: a PLIC, the S-mode timer, a 16550 serial port, a goldfish real-time clock, the
//! SiFive test device, a generic PCI Express host, fw_cfg and two flash banks, all described by a device tree.
//!
//! There is no M-mode and no firmware for it: the machine is the supervisor's execution environment and answers its
//! SBI calls itself ([`sbi`]), as KVM does for QEMU's virt.

mod boot;
mod build;
pub mod cpu;
mod dt;
mod info;
mod layout;
mod machine;
pub mod model;
pub mod plic;
mod sbi;
pub mod state;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tm_cpu_riscv64::arch::irq as ip;
use tm_devices::ecam::{Host as Pcie, IntxMap, NoMsi, Windows};
use tm_devices::flash::Flash;
use tm_devices::fw_cfg::{self, DmaMem, FwCfg};
use tm_devices::goldfish_rtc::GoldfishRtc;
use tm_devices::ns16550::Uart;
use tm_devices::virtio::{InputKind, VirtioGpu, VirtioInput};
use tm_memory::PhysMem;

pub use layout::{FLASH_BLOCK, TIMEBASE, irq, map};
pub use model::Model;

/// This machine kind, for whoever runs it ([`tm_machine::Machine`], [`tm_machine::Build`]).
pub type Machine = Virt;

/// A power state change the machine asks for (every machine kind's).
pub use tm_machine::PowerRequest;

/// The PCIe host's windows.
pub const WINDOWS: Windows = Windows {
    ecam: map::PCIE_ECAM,
    ecam_size: map::PCIE_ECAM_SIZE,
    pio: map::PCIE_PIO,
    mmio: map::PCIE_MMIO,
    mmio_size: map::PCIE_MMIO_SIZE,
    mmio_high: map::PCIE_MMIO_HIGH,
    mmio_high_size: map::PCIE_MMIO_HIGH_SIZE,
};

/// The PCIe host's INTx lines on the PLIC (no address cells, one cell: the source).
pub const INTX: IntxMap = IntxMap {
    controller: dt::PLIC_PHANDLE,
    address_cells: 0,
    spec: |line| vec![irq::PCIE + line as u32],
};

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

/// A hart's power, as SBI's HSM extension sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HartPower {
    On,
    Off,
    /// HART_START was called: it starts at `entry` with a1 = `opaque`
    Starting {
        entry: u64,
        opaque: u64,
    },
}

/// What the machine keeps for each hart.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Hart {
    pub power: HartPower,
    /// the S-mode timer's comparator (`stimecmp`, or SBI's set_timer): its line is up while the time is not below it
    pub stimecmp: u64,
    /// an IPI was sent to it and not taken yet
    pub ipi: bool,
    /// the interrupts it takes (its `sie`, as it last said): a halted hart is woken for these only
    pub enabled: u64,
}

pub struct Virt {
    pub mem: PhysMem,
    pub ram: u64,
    pub model: Model,
    pub plic: plic::Plic,
    pub harts: Vec<Hart>,
    pub uart: Uart,
    pub rtc: GoldfishRtc,
    /// the PCI Express host and its devices
    pub pci: Pcie,
    pub fw_cfg: FwCfg,
    /// the firmware's variable store (none when a kernel is started directly)
    pub flash: Option<Flash>,
    /// the machine's clock (nanoseconds) and its reading at the start
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub boot_ns: u64,
    pub power: Option<PowerRequest>,
    /// harts an interrupt or a start request was raised for (bit per hart), for whoever runs them
    pub woken: u64,
    /// the machine's state was taken (Suspend): no input, no device time, until the save is given up
    pub frozen: bool,
    /// the world outside (the terminal), when the machine was built with one
    pub host: Option<Box<dyn tm_machine::Host>>,
}

impl Virt {
    /// A machine with `ram` bytes of RAM in `mem` (at [`map::RAM`]) and `harts` harts of CPU model `model`;
    /// `epoch_ns`: the host's wall clock at the start (the RTC's).
    pub fn new(
        mem: PhysMem,
        ram: u64,
        harts: usize,
        model: Model,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
        epoch_ns: u64,
    ) -> Virt {
        let boot_ns = clock();
        Virt {
            mem,
            ram,
            model,
            plic: plic::Plic::new(harts),
            harts: (0..harts)
                .map(|k| Hart {
                    power: if k == 0 {
                        HartPower::On
                    } else {
                        HartPower::Off
                    },
                    stimecmp: u64::MAX,
                    ipi: false,
                    enabled: ip::MASK,
                })
                .collect(),
            uart: Uart::new(),
            rtc: GoldfishRtc::new(epoch_ns),
            pci: Pcie::default(),
            fw_cfg: {
                let mut f = FwCfg::new();
                f.set(fw_cfg::NB_CPUS, (harts as u16).to_le_bytes().to_vec());
                f.set(fw_cfg::MAX_CPUS, (harts as u16).to_le_bytes().to_vec());
                f.set(fw_cfg::RAM_SIZE, ram.to_le_bytes().to_vec());
                f
            },
            flash: None,
            clock,
            boot_ns,
            power: None,
            woken: 0,
            frozen: false,
            host: None,
        }
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// The machine's time since its start (ns).
    pub fn elapsed(&self) -> u64 {
        self.now().saturating_sub(self.boot_ns)
    }

    /// The time (`time`, at [`TIMEBASE`]).
    pub fn time(&self) -> u64 {
        (self.elapsed() as u128 * TIMEBASE as u128 / 1_000_000_000) as u64
    }

    /// The devices' lines into the PLIC as they stand now.
    fn update_devices(&mut self) {
        let elapsed = self.elapsed();
        self.rtc.tick(elapsed);
        let u = self.uart.irq();
        self.plic.set(irq::UART, u);
        let r = self.rtc.irq();
        self.plic.set(irq::RTC, r);
        for (k, level) in self.pci.lines().into_iter().enumerate() {
            self.plic.set(irq::PCIE + k as u32, level);
        }
    }

    /// Hart `k`'s interrupt lines (bits of `sip`): SEIP from the PLIC, STIP from its comparator, SSIP if an IPI waits.
    pub fn lines(&mut self, k: usize) -> u64 {
        self.update_devices();
        let mut l = 0;
        if self.plic.seip(k) {
            l |= 1 << ip::SEI;
        }
        if self.time() >= self.harts[k].stimecmp {
            l |= 1 << ip::STI;
        }
        if self.harts[k].ipi {
            l |= 1 << ip::SSI;
        }
        l
    }

    /// [`Virt::lines`], the IPI taken (the hart keeps it pending in its own `sip`).
    pub fn take_lines(&mut self, k: usize) -> u64 {
        let l = self.lines(k);
        self.harts[k].ipi = false;
        l
    }

    /// When hart `k`'s comparator comes due (machine time, ns), if it takes timer interrupts and it is not due yet.
    pub fn next_timer_ns(&self, k: usize) -> Option<u64> {
        let h = &self.harts[k];
        if h.enabled & (1 << ip::STI) == 0 || h.stimecmp <= self.time() {
            return None;
        }
        let ns =
            (h.stimecmp as u128 * 1_000_000_000 / TIMEBASE as u128).min(u64::MAX as u128) as u64;
        Some(self.boot_ns.saturating_add(ns))
    }

    pub fn gpu(&self) -> Option<&VirtioGpu> {
        self.pci.bus.gpu()
    }

    fn gpu_mut(&mut self) -> Option<&mut VirtioGpu> {
        self.pci.bus.gpu_mut()
    }

    fn input(&mut self, kind: InputKind) -> Option<&mut VirtioInput> {
        self.pci.bus.inputs_mut().find(|i| i.kind() == kind)
    }

    /// The tablet's driver runs (the guest takes absolute pointer positions).
    pub fn tablet_in_use(&mut self) -> bool {
        self.input(InputKind::Tablet).is_some_and(|t| t.in_use())
    }

    /// What the GPU's scanout shows: (width, height, bytes a line, where its first pixel is, on the GPU worker's
    /// canvas).
    pub fn screen(&self) -> Option<(u32, u32, u32, u64, bool)> {
        let g = self.gpu()?;
        if let Some((w, h)) = g.screen_3d() {
            return Some((w, h, w * 4, 0, true));
        }
        let (w, h, stride, at) = g.screen()?;
        Some((w, h, stride, at as u64, false))
    }

    /// The machine's virtio console, if it has one.
    pub fn console(&mut self) -> Option<&mut tm_devices::virtio::VirtioConsole> {
        self.pci.bus.console_mut()
    }

    /// Keys from the terminal: to the virtio console once the guest's driver uses it (the guest's `hvc0`), to the
    /// serial port before (the firmware, the boot loader, early Linux).
    pub fn console_input(&mut self, bytes: &[u8]) {
        if self.frozen {
            return;
        }
        let mem = self.mem.clone();
        match self.console() {
            Some(c) if c.in_use() => c.push_input(bytes, &mem, &mut NoMsi),
            _ => self.uart.push_input(bytes),
        }
    }

    /// What the guest wrote to the terminal: the serial port's (and SBI's console's), then the virtio console's.
    pub fn console_output(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.uart.out);
        if let Some(c) = self.console() {
            out.append(&mut c.out);
        }
        out
    }

    /// The terminal's size: the virtio console's (the guest resizes its `hvc0`).
    pub fn console_size(&mut self, cols: u16, rows: u16) {
        if self.frozen {
            return;
        }
        if let Some(c) = self.console() {
            c.resize(cols, rows, &mut NoMsi);
        }
    }

    /// A disk request waits to be taken by the thread that serves the disks.
    /// The GPU's renderer's contents saved apart first (see `Machine::prepare_save`).
    pub fn prepare_save(&mut self) -> Result<bool, String> {
        let mem = self.mem.clone();
        match self.gpu_mut().map(|g| g.save_step(&mem, &mut NoMsi)) {
            None
            | Some(tm_devices::virtio::GpuSave::Nothing | tm_devices::virtio::GpuSave::Saved(_)) => {
                Ok(true)
            }
            Some(tm_devices::virtio::GpuSave::NotYet) => Ok(false),
            Some(tm_devices::virtio::GpuSave::Failed(why)) => Err(why.into()),
        }
    }

    pub fn io_waiting(&self) -> bool {
        self.pci.bus.blks().any(|b| b.has_requests(&self.mem))
    }

    /// The screen size the page would like.
    pub fn prefer_screen(&mut self, width: u32, height: u32) {
        if let Some(g) = self.gpu_mut() {
            g.set_preferred(width, height, &mut NoMsi);
        }
    }

    /// The user's pointer at (x, y) in the screen's pixels, with these buttons: to the tablet.
    pub fn pointer(&mut self, x: i32, y: i32, buttons: u32) {
        let (w, h) = self.screen().map_or((1024, 768), |s| (s.0, s.1));
        let mem = self.mem.clone();
        if let Some(t) = self.input(InputKind::Tablet).filter(|t| t.in_use()) {
            t.pointer(
                x.max(0) as u32,
                y.max(0) as u32,
                (w, h),
                buttons,
                &mem,
                &mut NoMsi,
            );
        }
    }

    /// The wheel turned `steps` (positive: toward the user).
    pub fn wheel(&mut self, steps: i32) {
        let mem = self.mem.clone();
        if let Some(t) = self.input(InputKind::Tablet).filter(|t| t.in_use()) {
            t.wheel(-steps, &mem, &mut NoMsi);
        }
    }

    /// A key from the user (scan code set 1 bytes): to the keyboard.
    pub fn key(&mut self, bytes: &[u8]) {
        let mem = self.mem.clone();
        if let Some(k) = self.input(InputKind::Keyboard) {
            k.key(bytes, &mem, &mut NoMsi);
        }
    }

    /// Look at the devices and every hart's lines: a hart one of whose enabled lines is up is woken (`woken`).
    /// Returns when something next needs attention (nanoseconds of the machine's clock), if anything is armed.
    pub fn poll(&mut self) -> Option<u64> {
        // the terminal: its keys in (dropped while frozen), what the guest wrote out
        if let Some(mut host) = self.host.take() {
            let mut buf = [0u8; 256];
            let n = host.console_in(&mut buf);
            if n > 0 {
                self.console_input(&buf[..n]);
            }
            let out = self.console_output();
            if !out.is_empty() {
                host.console_out(&out);
            }
            // the guest agent's port: what the page sent, as much as the port takes
            let mut bytes = [0u8; 16 * 1024];
            let room = self
                .pci
                .bus
                .serial()
                .map_or(0, |a| a.room())
                .min(bytes.len());
            let n = host.agent_in(&mut bytes[..room]);
            let mem = self.mem.clone();
            if let Some(a) = self.pci.bus.serial_mut() {
                if n > 0 && !self.frozen {
                    a.send(&bytes[..n], &mem, &mut NoMsi);
                }
                if !a.out.is_empty() {
                    host.agent_out(&std::mem::take(&mut a.out));
                }
            }
            self.host = Some(host);
        }
        if self.frozen {
            return None;
        }
        // (a VirGL GPU: what the GPU worker finished is answered)
        let mem = self.mem.clone();
        if let Some(g) = self.gpu_mut() {
            g.poll(&mem, &mut NoMsi);
        }
        let mut next: Option<u64> = self.rtc.next_ns().map(|n| self.boot_ns.saturating_add(n));
        for k in 0..self.harts.len() {
            if self.lines(k) & self.harts[k].enabled != 0 {
                self.woken |= 1 << k;
            }
            if let Some(n) = self.next_timer_ns(k) {
                next = Some(next.map_or(n, |m| m.min(n)));
            }
        }
        next
    }

    /// The machine as it stands, for diagnosis: each hart's power, lines and comparator, the PLIC's view of the
    /// devices' sources, the PCI functions' queues.
    pub fn describe(&mut self) -> String {
        let mut s = String::new();
        let time = self.time();
        for k in 0..self.harts.len() {
            let h = self.harts[k];
            let lines = self.lines(k);
            s += &format!(
                "hart {k}: {:?}; lines {lines:#x} enabled {:#x} stimecmp {:#x} (time {time:#x})\n",
                h.power, h.enabled, h.stimecmp
            );
        }
        for src in [
            irq::UART,
            irq::RTC,
            irq::PCIE,
            irq::PCIE + 1,
            irq::PCIE + 2,
            irq::PCIE + 3,
        ] {
            s += &format!("  {}\n", self.plic.describe(src));
        }
        s += &format!("{}\n", self.uart.describe());
        let mem = self.mem.clone();
        for d in &self.pci.bus.devices {
            s += &format!(
                "pci 00:{:02x}.0 intx {}: {}\n",
                d.dev,
                d.function.intx(),
                d.function.describe(&mem)
            );
        }
        s
    }

    /// After something that may raise a hart's external line (a device's register, the PLIC's): every hart whose
    /// enabled lines are up is woken.
    fn wake_harts(&mut self) {
        for k in 0..self.harts.len() {
            if self.lines(k) & self.harts[k].enabled != 0 {
                self.woken |= 1 << k;
            }
        }
    }

    pub fn mmio_read(&mut self, _k: usize, pa: u64, size: u32) -> u64 {
        let plic_end = map::PLIC + plic::size(self.harts.len());
        match pa {
            _ if (map::PLIC..plic_end).contains(&pa) => self.plic.read(pa - map::PLIC) as u64,
            _ if (map::UART..map::UART + 0x100).contains(&pa) => {
                let v = self.uart.read((pa - map::UART) as u16) as u64;
                // (a read may lower its line: the receive register)
                self.wake_harts();
                v
            }
            _ if (map::RTC..map::RTC + 0x1000).contains(&pa) => {
                let e = self.elapsed();
                self.rtc.read(pa - map::RTC, e) as u64
            }
            _ if (map::TEST..map::TEST + 0x1000).contains(&pa) => 0,
            _ if (map::PCIE_ECAM..map::PCIE_ECAM + map::PCIE_ECAM_SIZE).contains(&pa) => {
                self.pci.ecam_read(pa - map::PCIE_ECAM, size)
            }
            _ if (map::FW_CFG..map::FW_CFG + map::FW_CFG_SIZE).contains(&pa) => {
                self.fw_cfg.mmio_read(pa - map::FW_CFG, size)
            }
            _ if self.flash.as_ref().is_some_and(|f| f.contains(pa)) => {
                self.flash.as_ref().unwrap().read(pa, size)
            }
            _ => {
                // a device's BAR, or nothing: all ones, as an open bus
                let v = self.pci.mmio_read(pa, size);
                self.wake_harts();
                v.unwrap_or(u64::MAX >> (64 - 8 * size))
            }
        }
    }

    pub fn mmio_write(&mut self, _k: usize, pa: u64, size: u32, v: u64) {
        let plic_end = map::PLIC + plic::size(self.harts.len());
        match pa {
            _ if (map::PLIC..plic_end).contains(&pa) => {
                self.plic.write(pa - map::PLIC, v as u32);
            }
            _ if (map::UART..map::UART + 0x100).contains(&pa) => {
                self.uart.write((pa - map::UART) as u16, v as u8);
            }
            _ if (map::RTC..map::RTC + 0x1000).contains(&pa) => {
                let e = self.elapsed();
                self.rtc.write(pa - map::RTC, v as u32, e);
            }
            _ if (map::TEST..map::TEST + 0x1000).contains(&pa) => {
                // FAIL (0x3333, with a code in the high half), PASS (0x5555: power off), RESET (0x7777)
                match v as u16 {
                    0x3333 | 0x5555 => self.power = Some(PowerRequest::Off),
                    0x7777 => self.power = Some(PowerRequest::Reset),
                    _ => {}
                }
            }
            _ if (map::PCIE_ECAM..map::PCIE_ECAM + map::PCIE_ECAM_SIZE).contains(&pa) => {
                self.pci.ecam_write(pa - map::PCIE_ECAM, size, v);
            }
            _ if (map::FW_CFG..map::FW_CFG + map::FW_CFG_SIZE).contains(&pa) => {
                if let Some(addr) = self.fw_cfg.mmio_write(pa - map::FW_CFG, size, v) {
                    let mem = self.mem.clone();
                    self.fw_cfg.dma(addr, &mut Dma(&mem), &mut |_, _| {});
                }
            }
            _ if self.flash.as_ref().is_some_and(|f| f.contains(pa)) => {
                self.flash.as_mut().unwrap().write(pa, size, v)
            }
            _ => {
                self.pci.mmio_write(pa, size, v, &self.mem);
            }
        }
        self.wake_harts();
    }
}
