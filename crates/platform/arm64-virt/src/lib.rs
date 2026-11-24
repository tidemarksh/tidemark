//! The arm64 machine: QEMU's `virt` board (`docs/system/arm/virt.rst` in QEMU; the same physical address map), as
//! Linux and EDK2's ArmVirtQemu know it: GICv3, the generic timer, a PL011 serial port, a PL031 real-time clock,
//! PSCI over HVC, all described by a device tree (no ACPI).

mod build;
pub mod cpu;
pub mod fdt;
pub mod gic;
mod machine;
pub mod pci;
pub mod state;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use tm_devices::flash::Flash;
use tm_devices::fw_cfg::{self, DmaMem, FwCfg};
use tm_isa_arm64::arch::{ArchState, daif};
use tm_isa_arm64::platform::{CallOutcome, SysReg};
use tm_memory::{PhysMem, Region};

use crate::gic::Gic;
use crate::pci::{Function, NoMsi, Pcie};
use tm_devices::pl011::Pl011;
use tm_devices::pl031::Pl031;
use tm_devices::pl061;
use tm_devices::virtio::{InputKind, VirtioGpu, VirtioInput};

/// The physical address map (QEMU's virt with `highmem`).
/// This machine kind, for whoever runs it ([`tm_machine::Machine`], [`tm_machine::Build`]).
pub type Machine = Virt;
/// Its instruction set's interpreting engine.
pub use tm_isa_arm64::engine::Interpreting;
/// Its instruction set's translating engine.
pub use tm_isa_arm64::engine::Translating;

pub mod map {
    /// the two flash banks: the firmware's code (read only), its variable store
    pub const FLASH0: u64 = 0x0000_0000;
    pub const FLASH1: u64 = 0x0400_0000;
    pub const FLASH_SIZE: u64 = 0x0400_0000;
    pub const GICD: u64 = 0x0800_0000;
    pub const GICR: u64 = 0x080a_0000;
    /// each processor's redistributor: the RD frame and the SGI frame
    pub const GICR_STRIDE: u64 = 0x2_0000;
    pub const UART: u64 = 0x0900_0000;
    pub const RTC: u64 = 0x0901_0000;
    pub const FW_CFG: u64 = 0x0902_0000;
    pub const FW_CFG_SIZE: u64 = 0x18;
    pub const GPIO: u64 = 0x0903_0000;
    pub const PCIE_MMIO: u64 = 0x1000_0000;
    pub const PCIE_MMIO_SIZE: u64 = 0x2eff_0000;
    pub const PCIE_PIO: u64 = 0x3eff_0000;
    pub const RAM: u64 = 0x4000_0000;
    pub const PCIE_ECAM: u64 = 0x40_1000_0000;
    pub const PCIE_ECAM_SIZE: u64 = 0x1000_0000;
    pub const PCIE_MMIO_HIGH: u64 = 0x80_0000_0000;
    pub const PCIE_MMIO_HIGH_SIZE: u64 = 0x80_0000_0000;
}

/// The interrupt IDs: SPI n is ID 32 + n.
pub mod irq {
    pub const UART: u32 = 1;
    pub const RTC: u32 = 2;
    /// the PL061 (the power button)
    pub const GPIO: u32 = 7;
    /// the PCIe host's INTA..INTD
    pub const PCIE: u32 = 3;
    /// the generic timer's private interrupts: virtual, physical (non-secure EL1)
    pub const TIMER_VIRT: u32 = 27;
    pub const TIMER_PHYS: u32 = 30;
}

/// The variable store's erase block (QEMU's virt flash: 256 KiB sectors).
pub const FLASH_BLOCK: usize = 0x4_0000;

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

/// The generic timer's counter frequency (QEMU's).
pub const CNTFRQ: u64 = 62_500_000;

/// One processor's generic timer: the physical and virtual timers (CNTVOFF is zero: both count the same).
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Timer {
    pub v_ctl: u64,
    pub v_cval: u64,
    pub p_ctl: u64,
    pub p_cval: u64,
}

impl Timer {
    fn fires(ctl: u64, cval: u64, count: u64) -> bool {
        ctl & 1 != 0 && ctl & 2 == 0 && count >= cval
    }
}

/// A power state change the machine asks for (every machine kind's).
pub use tm_machine::PowerRequest;

/// A processor's power state, as PSCI sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CpuPower {
    On,
    Off,
    /// CPU_ON was called: it starts at `entry` with X0 = `context`
    Starting {
        entry: u64,
        context: u64,
    },
}

pub struct Virt {
    pub mem: PhysMem,
    pub ram: u64,
    pub gic: Gic,
    pub timers: Vec<Timer>,
    pub uart: Pl011,
    pub rtc: Pl031,
    /// the GPIO controller with the power button
    pub gpio: pl061::Pl061,
    /// the PCI Express host and its devices
    pub pci: Pcie,
    pub fw_cfg: FwCfg,
    /// the firmware's variable store (none when a kernel is started directly)
    pub flash: Option<Flash>,
    /// the machine's clock (nanoseconds) and its reading at the start
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub boot_ns: u64,
    pub power: Option<PowerRequest>,
    pub cpus: Vec<CpuPower>,
    pub mpidr: Vec<u64>,
    /// processors an interrupt or a start request was raised for (bit per processor), for whoever runs them
    pub woken: u64,
    /// the machine's state was taken (Suspend): no input, no device time, until the save is given up
    pub frozen: bool,
    /// counts of the accesses to the variable store's flash, by kind and offset, for diagnosis (when set)
    pub flash_trace: Option<std::collections::BTreeMap<(bool, u64, u64), u64>>,
    /// the world outside (the terminal), when the machine was built with one
    pub host: Option<Box<dyn tm_machine::Host>>,
    /// per processor: its IRQ line as last computed, and until when that holds without a change (the next timer
    /// deadline, in counter ticks); `dirty`: something changed since
    lines: Vec<(bool, u64)>,
    dirty: bool,
}

/// MPIDR_EL1 of processor `k`: Aff0 = k, the RES1 bit 31.
pub fn mpidr(k: usize) -> u64 {
    (1 << 31) | k as u64
}

impl Virt {
    /// A machine with `ram` bytes of RAM in `mem` (at [`map::RAM`]) and `cpus` processors; `epoch_secs`: the
    /// host's wall clock at the start (the RTC's).
    pub fn new(
        mem: PhysMem,
        ram: u64,
        cpus: usize,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
        epoch_secs: u64,
    ) -> Virt {
        let mpidrs: Vec<u64> = (0..cpus).map(mpidr).collect();
        let boot_ns = clock();
        Virt {
            mem,
            ram,
            gic: Gic::new(&mpidrs),
            timers: vec![Timer::default(); cpus],
            uart: Pl011::default(),
            rtc: Pl031::new(epoch_secs),
            gpio: pl061::Pl061::default(),
            pci: Pcie::default(),
            fw_cfg: {
                let mut f = FwCfg::new();
                f.set(fw_cfg::NB_CPUS, (cpus as u16).to_le_bytes().to_vec());
                f.set(fw_cfg::MAX_CPUS, (cpus as u16).to_le_bytes().to_vec());
                f.set(fw_cfg::RAM_SIZE, ram.to_le_bytes().to_vec());
                f
            },
            flash: None,
            clock,
            boot_ns,
            power: None,
            cpus: (0..cpus)
                .map(|k| if k == 0 { CpuPower::On } else { CpuPower::Off })
                .collect(),
            lines: vec![(false, 0); mpidrs.len()],
            mpidr: mpidrs,
            woken: 0,
            frozen: false,
            flash_trace: None,
            host: None,
            dirty: true,
        }
    }

    /// The guest-physical regions of RAM (for the engine's `new_ram`).
    pub fn ram_regions(ram: u64) -> Vec<Region> {
        Self::regions(ram, 0)
    }

    /// The regions of the backing store: RAM, then the firmware's code (`code` bytes, mapped at flash bank 0).
    pub fn regions(ram: u64, code: u64) -> Vec<Region> {
        let mut r = Vec::new();
        if code > 0 {
            r.push(Region {
                guest: map::FLASH0,
                len: code,
                offset: ram,
            });
        }
        r.push(Region {
            guest: map::RAM,
            len: ram,
            offset: 0,
        });
        r
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// The counter (CNTPCT, CNTVCT).
    pub fn count(&self) -> u64 {
        let ns = self.now().saturating_sub(self.boot_ns);
        (ns as u128 * CNTFRQ as u128 / 1_000_000_000) as u64
    }

    /// The timers' lines of processor `k` as they stand now.
    fn update_timer(&mut self, k: usize) {
        let c = self.count();
        let t = self.timers[k];
        self.gic
            .set_ppi(k, irq::TIMER_VIRT, Timer::fires(t.v_ctl, t.v_cval, c));
        self.gic
            .set_ppi(k, irq::TIMER_PHYS, Timer::fires(t.p_ctl, t.p_cval, c));
    }

    /// The devices' lines as they stand now.
    fn update_devices(&mut self) {
        let u = self.uart.irq();
        self.gic.set_spi(irq::UART, u);
        let g = self.gpio.irq();
        self.gic.set_spi(irq::GPIO, g);
        for (k, level) in self.pci.lines().into_iter().enumerate() {
            self.gic.set_spi(irq::PCIE + k as u32, level);
        }
    }

    /// The cached IRQ line of processor `k`, whether it is dirty, the counter, and the line computed afresh (for
    /// debugging).
    pub fn describe_line(&mut self, k: usize) -> String {
        let cached = self.lines[k];
        let dirty = self.dirty;
        let c = self.count();
        self.update_timer(k);
        self.update_devices();
        format!(
            "cached {cached:?}, dirty {dirty}, count {c}, fresh {}, timer {:?}",
            self.gic.signal(k, true),
            self.timers[k]
        )
    }

    pub fn gpu(&self) -> Option<&VirtioGpu> {
        self.pci.functions.iter().find_map(|f| match f {
            Function::Gpu(g) => Some(g),
            _ => None,
        })
    }

    fn gpu_mut(&mut self) -> Option<&mut VirtioGpu> {
        self.pci.functions.iter_mut().find_map(|f| match f {
            Function::Gpu(g) => Some(g),
            _ => None,
        })
    }

    fn input(&mut self, kind: InputKind) -> Option<&mut VirtioInput> {
        self.pci.functions.iter_mut().find_map(|f| match f {
            Function::Input(i) if i.kind() == kind => Some(i),
            _ => None,
        })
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
        self.pci.functions.iter_mut().find_map(|f| match f {
            pci::Function::Console(c) => Some(c),
            _ => None,
        })
    }

    /// Keys from the terminal: to the virtio console once the guest's driver uses it (the guest's `hvc0`), to the
    /// serial port before (the firmware, the boot loader, early Linux).
    pub fn console_input(&mut self, bytes: &[u8]) {
        if self.frozen {
            return;
        }
        let mem = self.mem.clone();
        match self.console() {
            Some(c) if c.in_use() => c.push_input(bytes, &mem, &mut pci::NoMsi),
            _ => self.uart.input(bytes),
        }
        self.dirty = true;
    }

    /// What the guest wrote to the terminal: the serial port's, then the virtio console's.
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
            c.resize(cols, rows, &mut pci::NoMsi);
        }
        self.dirty = true;
    }

    /// A disk request waits to be taken by the thread that serves the disks.
    pub fn io_waiting(&self) -> bool {
        self.pci.functions.iter().any(|f| match f {
            pci::Function::Blk(b) => b.has_requests(&self.mem),
            _ => false,
        })
    }

    /// The power button was pressed (the guest's `gpio-keys` reports KEY_POWER).
    pub fn power_button(&mut self) {
        if self.frozen {
            return;
        }
        let now = self.now();
        self.gpio.press_power(now);
        self.dirty = true;
    }

    /// The screen size the page would like.
    pub fn prefer_screen(&mut self, width: u32, height: u32) {
        if let Some(g) = self.gpu_mut() {
            g.set_preferred(width, height, &mut NoMsi);
        }
        self.dirty = true;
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
        self.dirty = true;
    }

    /// The wheel turned `steps` (positive: toward the user).
    pub fn wheel(&mut self, steps: i32) {
        let mem = self.mem.clone();
        if let Some(t) = self.input(InputKind::Tablet).filter(|t| t.in_use()) {
            t.wheel(-steps, &mem, &mut NoMsi);
        }
        self.dirty = true;
    }

    /// A key from the user (scan code set 1 bytes): to the keyboard.
    pub fn key(&mut self, bytes: &[u8]) {
        let mem = self.mem.clone();
        if let Some(k) = self.input(InputKind::Keyboard) {
            k.key(bytes, &mem, &mut NoMsi);
        }
        self.dirty = true;
    }

    /// Look at every processor's timers and interrupt line: a processor whose line is up is woken (`woken`).
    /// Returns when a timer next needs attention (nanoseconds of the machine's clock), if one is armed.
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
            self.host = Some(host);
        }
        if self.frozen {
            return None;
        }
        self.dirty = true;
        let now = self.now();
        self.gpio.tick(now);
        // (a VirGL GPU: what the GPU worker finished is answered)
        let mem = self.mem.clone();
        if let Some(g) = self.gpu_mut() {
            g.poll(&mem, &mut NoMsi);
        }
        let mut next: Option<u64> = None;
        for k in 0..self.mpidr.len() {
            if self.irq_pending(k) {
                self.woken |= 1 << k;
            }
            if let Some(n) = self.next_timer_ns(k) {
                next = Some(next.map_or(n, |m| m.min(n)));
            }
        }
        next
    }

    /// The machine as it stands, for diagnosis: each processor's line and timers, the GIC's view of the timer and the
    /// PCI lines, the PCI functions' queues.
    pub fn describe(&mut self) -> String {
        let mut s = String::new();
        for k in 0..self.mpidr.len() {
            let power = self.cpus[k];
            let line = self.describe_line(k);
            s += &format!("cpu {k}: {power:?}; {line}\n");
            s += &format!("  {}\n", self.gic.describe(k, irq::TIMER_VIRT));
        }
        for n in 0..4 {
            s += &format!("  {}\n", self.gic.describe(0, 32 + irq::PCIE + n));
        }
        s += &format!(
            "{}\n  {}\n",
            self.uart.describe(),
            self.gic.describe(0, 32 + irq::UART)
        );
        let mem = self.mem.clone();
        for (k, f) in self.pci.functions.iter().enumerate() {
            s += &format!(
                "pci 00:{:02x}.0 intx {}: {}\n",
                k + 1,
                f.intx(),
                f.describe(&mem)
            );
        }
        s
    }

    /// Something that may change an interrupt line happened (a device's state, a GIC or timer register).
    pub fn changed(&mut self) {
        self.dirty = true;
    }

    /// Processor `k`'s IRQ line: computed again when something changed or its timer may have come due.
    pub fn irq_pending(&mut self, k: usize) -> bool {
        let c = self.count();
        let (line, valid_until) = self.lines[k];
        if !self.dirty && c < valid_until {
            return line;
        }
        self.update_timer(k);
        self.update_devices();
        let line = self.gic.signal(k, true);
        let t = self.timers[k];
        let next = [(t.v_ctl, t.v_cval), (t.p_ctl, t.p_cval)]
            .into_iter()
            .filter(|(ctl, cval)| ctl & 3 == 1 && *cval > c)
            .map(|(_, cval)| cval)
            .min()
            .unwrap_or(u64::MAX);
        self.lines[k] = (line, next);
        if self.mpidr.len() == 1 {
            self.dirty = false;
        }
        line
    }

    pub fn fiq_pending(&mut self, k: usize) -> bool {
        self.gic.signal(k, false)
    }

    /// When processor `k`'s next timer fires (nanoseconds of the machine's clock), if one is armed and not due yet.
    pub fn next_timer_ns(&self, k: usize) -> Option<u64> {
        let t = self.timers[k];
        let c = self.count();
        let at = |ctl: u64, cval: u64| (ctl & 3 == 1 && cval > c).then_some(cval);
        let cval = [at(t.v_ctl, t.v_cval), at(t.p_ctl, t.p_cval)]
            .into_iter()
            .flatten()
            .min()?;
        let ns = (cval as u128 * 1_000_000_000 / CNTFRQ as u128).min(u64::MAX as u128) as u64;
        Some(self.boot_ns.saturating_add(ns))
    }

    pub fn mmio_read(&mut self, k: usize, pa: u64, size: u32) -> u64 {
        let last = self.mpidr.len() - 1;
        // (a read may change a device's state: the PL011's receive register)
        self.dirty = true;
        match pa {
            _ if (map::GICD..map::GICD + 0x1_0000).contains(&pa) => {
                self.gic.dist_read(pa - map::GICD, size)
            }
            _ if (map::GICR..map::GICR + map::GICR_STRIDE * self.mpidr.len() as u64)
                .contains(&pa) =>
            {
                let cpu = ((pa - map::GICR) / map::GICR_STRIDE) as usize;
                self.gic
                    .redist_read(cpu, (pa - map::GICR) % map::GICR_STRIDE, size, cpu == last)
            }
            _ if (map::UART..map::UART + 0x1000).contains(&pa) => self.uart.read(pa - map::UART),
            _ if (map::RTC..map::RTC + 0x1000).contains(&pa) => {
                let elapsed = self.now().saturating_sub(self.boot_ns) / 1_000_000_000;
                self.rtc.read(pa - map::RTC, elapsed)
            }
            _ if (map::PCIE_ECAM..map::PCIE_ECAM + map::PCIE_ECAM_SIZE).contains(&pa) => {
                self.pci.ecam_read(pa - map::PCIE_ECAM, size)
            }
            _ if (map::GPIO..map::GPIO + 0x1000).contains(&pa) => self.gpio.read(pa - map::GPIO),
            _ if (map::FW_CFG..map::FW_CFG + map::FW_CFG_SIZE).contains(&pa) => {
                self.fw_cfg.mmio_read(pa - map::FW_CFG, size)
            }
            _ if self.flash.as_ref().is_some_and(|f| f.contains(pa)) => {
                let v = self.flash.as_ref().unwrap().read(pa, size);
                if let Some(t) = self.flash_trace.as_mut() {
                    *t.entry((false, pa - map::FLASH1, v)).or_default() += 1;
                }
                v
            }
            _ => {
                let _ = k;
                // a device's BAR, or nothing: all ones, as an open bus
                self.pci
                    .mmio_read(pa, size)
                    .unwrap_or(u64::MAX >> (64 - 8 * size))
            }
        }
    }

    pub fn mmio_write(&mut self, k: usize, pa: u64, size: u32, v: u64) {
        let _ = k;
        self.dirty = true;
        match pa {
            _ if (map::GICD..map::GICD + 0x1_0000).contains(&pa) => {
                self.gic.dist_write(pa - map::GICD, size, v);
                self.woken = u64::MAX >> (64 - self.mpidr.len());
            }
            _ if (map::GICR..map::GICR + map::GICR_STRIDE * self.mpidr.len() as u64)
                .contains(&pa) =>
            {
                let cpu = ((pa - map::GICR) / map::GICR_STRIDE) as usize;
                self.gic
                    .redist_write(cpu, (pa - map::GICR) % map::GICR_STRIDE, size, v);
                self.woken |= 1 << cpu;
            }
            _ if (map::UART..map::UART + 0x1000).contains(&pa) => {
                self.uart.write(pa - map::UART, v);
                self.woken |= 1;
            }
            _ if (map::RTC..map::RTC + 0x1000).contains(&pa) => {
                let elapsed = self.now().saturating_sub(self.boot_ns) / 1_000_000_000;
                self.rtc.write(pa - map::RTC, v, elapsed);
            }
            _ if (map::PCIE_ECAM..map::PCIE_ECAM + map::PCIE_ECAM_SIZE).contains(&pa) => {
                self.pci.ecam_write(pa - map::PCIE_ECAM, size, v);
            }
            _ if (map::GPIO..map::GPIO + 0x1000).contains(&pa) => {
                self.gpio.write(pa - map::GPIO, v)
            }
            _ if (map::FW_CFG..map::FW_CFG + map::FW_CFG_SIZE).contains(&pa) => {
                if let Some(addr) = self.fw_cfg.mmio_write(pa - map::FW_CFG, size, v) {
                    let mem = self.mem.clone();
                    self.fw_cfg.dma(addr, &mut Dma(&mem), &mut |_, _| {});
                }
            }
            _ if self.flash.as_ref().is_some_and(|f| f.contains(pa)) => {
                if let Some(t) = self.flash_trace.as_mut() {
                    *t.entry((true, pa - map::FLASH1, v)).or_default() += 1;
                }
                self.flash.as_mut().unwrap().write(pa, size, v)
            }
            _ => {
                self.pci.mmio_write(pa, size, v, &self.mem);
            }
        }
    }

    /// A system register the machine provides, for processor `k`: the timer's and the GIC CPU interface's.
    pub fn sysreg_read(&mut self, k: usize, reg: SysReg) -> Option<u64> {
        if reg.op0() == 3 && reg.op1() == 3 && reg.crn() == 14 {
            let c = self.count();
            let t = &self.timers[k];
            let status = |ctl: u64, cval: u64| ctl & 3 | if c >= cval { 4 } else { 0 };
            return Some(match (reg.crm(), reg.op2()) {
                (0, 0) => CNTFRQ,
                (0, 1) | (0, 2) => c,
                (2, 0) => t.p_cval.wrapping_sub(c) as u32 as i32 as i64 as u64 & 0xffff_ffff,
                (2, 1) => status(t.p_ctl, t.p_cval),
                (2, 2) => t.p_cval,
                (3, 0) => t.v_cval.wrapping_sub(c) as u32 as u64,
                (3, 1) => status(t.v_ctl, t.v_cval),
                (3, 2) => t.v_cval,
                _ => return None,
            });
        }
        self.update_timer(k);
        self.update_devices();
        // (acknowledging an interrupt changes the lines)
        self.dirty = true;
        self.gic.sysreg_read(k, reg)
    }

    pub fn sysreg_write(&mut self, k: usize, reg: SysReg, v: u64) -> Option<()> {
        self.dirty = true;
        if reg.op0() == 3 && reg.op1() == 3 && reg.crn() == 14 {
            let c = self.count();
            let t = &mut self.timers[k];
            match (reg.crm(), reg.op2()) {
                (2, 0) => t.p_cval = c.wrapping_add(v as u32 as i32 as i64 as u64),
                (2, 1) => t.p_ctl = v & 3,
                (2, 2) => t.p_cval = v,
                (3, 0) => t.v_cval = c.wrapping_add(v as u32 as i32 as i64 as u64),
                (3, 1) => t.v_ctl = v & 3,
                (3, 2) => t.v_cval = v,
                _ => return None,
            }
            self.woken |= 1 << k;
            return Some(());
        }
        let r = self.gic.sysreg_write(k, reg, v);
        // (an SGI may be for others)
        self.woken = u64::MAX >> (64 - self.mpidr.len());
        r
    }

    /// PSCI (DEN 0022) over HVC, for processor `k`.
    pub fn psci(&mut self, k: usize, x: &mut [u64; 31]) -> CallOutcome {
        const NOT_SUPPORTED: u64 = -1i64 as u64;
        const INVALID: u64 = -2i64 as u64;
        const ALREADY_ON: u64 = -4i64 as u64;
        let fid = x[0] as u32;
        let r = match fid {
            0x8400_0000 => 0x0001_0000,
            0x8400_0001 | 0xc400_0001 => 0,
            0x8400_0002 => {
                self.cpus[k] = CpuPower::Off;
                return CallOutcome::Off;
            }
            0x8400_0003 | 0xc400_0003 => {
                let target = self
                    .mpidr
                    .iter()
                    .position(|m| m & 0xff_00ff_ffff == x[1] & 0xff_00ff_ffff);
                match target {
                    None => INVALID,
                    Some(t) if self.cpus[t] != CpuPower::Off => ALREADY_ON,
                    Some(t) => {
                        self.cpus[t] = CpuPower::Starting {
                            entry: x[2],
                            context: x[3],
                        };
                        self.woken |= 1 << t;
                        0
                    }
                }
            }
            0x8400_0004 | 0xc400_0004 => {
                match self
                    .mpidr
                    .iter()
                    .position(|m| m & 0xff_00ff_ffff == x[1] & 0xff_00ff_ffff)
                {
                    None => INVALID,
                    Some(t) => match self.cpus[t] {
                        CpuPower::On => 0,
                        CpuPower::Off => 1,
                        CpuPower::Starting { .. } => 2,
                    },
                }
            }
            // MIGRATE_INFO_TYPE: no trusted OS
            0x8400_0006 => 2,
            0x8400_0008 => {
                self.power = Some(PowerRequest::Off);
                0
            }
            0x8400_0009 => {
                self.power = Some(PowerRequest::Reset);
                0
            }
            0x8400_000a => match x[1] as u32 {
                0x8400_0000 | 0x8400_0001 | 0xc400_0001 | 0x8400_0002 | 0x8400_0003
                | 0xc400_0003 | 0x8400_0004 | 0xc400_0004 | 0x8400_0006 | 0x8400_0008
                | 0x8400_0009 | 0x8400_000a => 0,
                _ => NOT_SUPPORTED,
            },
            _ => NOT_SUPPORTED,
        };
        x[0] = r;
        CallOutcome::Done
    }

    /// The state a processor starts in after PSCI's CPU_ON: EL1, MMU off, interrupts masked, at `entry` with X0 =
    /// `context`.
    pub fn start_state(&self, k: usize, entry: u64, context: u64) -> ArchState {
        let mut st = ArchState::default();
        st.sys.mpidr_el1 = self.mpidr[k];
        st.pc = entry;
        st.x[0] = context;
        st.pstate.daif = daif::D | daif::A | daif::I | daif::F;
        st
    }

    /// The device tree of this machine.
    pub fn device_tree(&self, bootargs: &str, initrd: Option<(u64, u64)>) -> Vec<u8> {
        let mut f = fdt::Fdt::new();
        f.begin("");
        f.strings("compatible", &["linux,dummy-virt"]);
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.u32s("interrupt-parent", &[1]);
        f.string("model", "tidemark arm64 virt");

        f.begin("chosen");
        if !bootargs.is_empty() {
            f.string("bootargs", bootargs);
        }
        f.string("stdout-path", "/pl011@9000000");
        if let Some((start, end)) = initrd {
            f.u64("linux,initrd-start", start);
            f.u64("linux,initrd-end", end);
        }
        f.end();

        f.begin(&format!("memory@{:x}", map::RAM));
        f.string("device_type", "memory");
        f.u32s(
            "reg",
            &[0, map::RAM as u32, (self.ram >> 32) as u32, self.ram as u32],
        );
        f.end();

        f.begin("cpus");
        f.u32s("#address-cells", &[1]);
        f.u32s("#size-cells", &[0]);
        for (k, m) in self.mpidr.iter().enumerate() {
            f.begin(&format!("cpu@{k}"));
            f.string("device_type", "cpu");
            f.strings("compatible", &["arm,arm-v8"]);
            f.u32s("reg", &[(*m & 0xff_ffff) as u32]);
            f.string("enable-method", "psci");
            f.end();
        }
        f.end();

        f.begin("psci");
        f.strings("compatible", &["arm,psci-1.0", "arm,psci-0.2", "arm,psci"]);
        f.string("method", "hvc");
        f.u32s("cpu_suspend", &[0xc400_0001]);
        f.u32s("cpu_off", &[0x8400_0002]);
        f.u32s("cpu_on", &[0xc400_0003]);
        f.end();

        f.begin("timer");
        f.strings("compatible", &["arm,armv8-timer", "arm,armv7-timer"]);
        // the secure physical, non-secure physical, virtual and hypervisor timers (PPI, level-high)
        f.u32s("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]);
        f.empty("always-on");
        f.end();

        f.begin(&format!("intc@{:x}", map::GICD));
        f.u32s("phandle", &[1]);
        f.strings("compatible", &["arm,gic-v3"]);
        f.u32s("#interrupt-cells", &[3]);
        // (two address cells: the PCI host's interrupt-map names the GIC with a unit address of two cells)
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.empty("ranges");
        f.empty("interrupt-controller");
        f.u32s("#redistributor-regions", &[1]);
        let rsize = map::GICR_STRIDE * self.mpidr.len() as u64;
        f.u32s(
            "reg",
            &[
                0,
                map::GICD as u32,
                0,
                0x1_0000,
                0,
                map::GICR as u32,
                0,
                rsize as u32,
            ],
        );
        f.end();

        f.begin("apb-pclk");
        f.u32s("phandle", &[2]);
        f.strings("compatible", &["fixed-clock"]);
        f.u32s("#clock-cells", &[0]);
        f.u32s("clock-frequency", &[24_000_000]);
        f.string("clock-output-names", "clk24mhz");
        f.end();

        f.begin(&format!("pl011@{:x}", map::UART));
        f.strings("compatible", &["arm,pl011", "arm,primecell"]);
        f.u32s("reg", &[0, map::UART as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::UART, 4]);
        f.u32s("clocks", &[2, 2]);
        f.strings("clock-names", &["uartclk", "apb_pclk"]);
        f.end();

        f.begin(&format!("pl031@{:x}", map::RTC));
        f.strings("compatible", &["arm,pl031", "arm,primecell"]);
        f.u32s("reg", &[0, map::RTC as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::RTC, 4]);
        f.u32s("clocks", &[2]);
        f.strings("clock-names", &["apb_pclk"]);
        f.end();

        f.begin(&format!("pl061@{:x}", map::GPIO));
        f.u32s("phandle", &[3]);
        f.strings("compatible", &["arm,pl061", "arm,primecell"]);
        f.u32s("reg", &[0, map::GPIO as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::GPIO, 4]);
        f.empty("gpio-controller");
        f.u32s("#gpio-cells", &[2]);
        f.u32s("clocks", &[2]);
        f.strings("clock-names", &["apb_pclk"]);
        f.end();

        f.begin("gpio-keys");
        f.strings("compatible", &["gpio-keys"]);
        f.begin("poweroff");
        f.string("label", "GPIO Key Poweroff");
        // KEY_POWER
        f.u32s("linux,code", &[116]);
        f.u32s("gpios", &[3, pl061::POWER_LINE, 0]);
        f.end();
        f.end();

        self.pci.device_tree(&mut f, 1);

        f.begin(&format!("fw-cfg@{:x}", map::FW_CFG));
        f.strings("compatible", &["qemu,fw-cfg-mmio"]);
        f.u32s("reg", &[0, map::FW_CFG as u32, 0, map::FW_CFG_SIZE as u32]);
        f.empty("dma-coherent");
        f.end();

        if let Some(fl) = &self.flash {
            let _ = fl;
            f.begin("flash@0");
            f.strings("compatible", &["cfi-flash"]);
            f.u32s("bank-width", &[4]);
            let z = map::FLASH_SIZE as u32;
            f.u32s(
                "reg",
                &[0, map::FLASH0 as u32, 0, z, 0, map::FLASH1 as u32, 0, z],
            );
            f.end();
        }

        f.end();
        f.finish()
    }

    /// Start the firmware: its code is at flash bank 0 (in `mem` already, as [`Virt::regions`] maps it), its
    /// variable store `vars` in flash bank 1; the device tree at the start of RAM, where ArmVirtQemu looks for it
    /// (as QEMU puts it); the first processor at address 0.
    pub fn boot_firmware(&mut self, vars: Vec<u8>) -> Result<ArchState, String> {
        if vars.len() as u64 > map::FLASH_SIZE {
            return Err("the variable store is larger than its flash bank".into());
        }
        self.flash = Some(Flash::new(map::FLASH1, vars, FLASH_BLOCK));
        let dtb = self.device_tree("", None);
        self.mem
            .write(map::RAM, &dtb)
            .map_err(|_| "cannot write the device tree".to_string())?;
        let mut st = self.start_state(0, map::FLASH0, map::RAM);
        st.x[0] = map::RAM;
        Ok(st)
    }

    /// Linux's arm64 boot protocol (`Documentation/arch/arm64/booting.rst`): the Image `text_offset` from the start
    /// of RAM, the initrd after it, the device tree near the end of RAM; the first processor at the Image's start
    /// with X0 = the device tree, at EL1 with the MMU off and interrupts masked.
    pub fn boot_linux(
        &mut self,
        kernel: &[u8],
        initrd: Option<&[u8]>,
        bootargs: &str,
    ) -> Result<ArchState, String> {
        if kernel.len() < 64 || &kernel[56..60] != b"ARM\x64" {
            return Err("not an arm64 Linux Image".into());
        }
        let text_offset = u64::from_le_bytes(kernel[8..16].try_into().unwrap());
        let image_size =
            u64::from_le_bytes(kernel[16..24].try_into().unwrap()).max(kernel.len() as u64);
        let load = map::RAM + text_offset;
        let end_of = |a: u64, len: u64| (a + len).next_multiple_of(2 << 20);
        let initrd_at = end_of(load, image_size);
        let dtb_at = map::RAM + self.ram - (2 << 20);
        let initrd_range = initrd.map(|i| (initrd_at, initrd_at + i.len() as u64));
        if initrd_range.is_some_and(|(_, e)| e > dtb_at) || end_of(load, image_size) > dtb_at {
            return Err("the kernel and the initrd do not fit in RAM".into());
        }
        let dtb = self.device_tree(bootargs, initrd_range);
        let put = |mem: &PhysMem, at: u64, bytes: &[u8]| {
            mem.write(at, bytes)
                .map_err(|_| format!("cannot write RAM at {at:#x}"))
        };
        put(&self.mem, load, kernel)?;
        if let Some(i) = initrd {
            put(&self.mem, initrd_at, i)?;
        }
        put(&self.mem, dtb_at, &dtb)?;
        let mut st = self.start_state(0, load, dtb_at);
        st.x[0] = dtb_at;
        Ok(st)
    }
}
