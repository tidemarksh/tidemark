//! The AArch64 machine: QEMU's `virt` board (`docs/system/arm/virt.rst` in QEMU; the same physical address map), as
//! Linux and EDK2's ArmVirtQemu know it: GICv3, the generic timer, a PL011 serial port, a PL031 real-time clock,
//! PSCI over HVC, all described by a device tree (no ACPI).

mod boot;
mod build;
pub mod cpu;
mod dt;
pub mod gic;
mod info;
mod layout;
mod machine;
pub mod pci;
mod psci;
pub mod state;
mod timer;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use tm_devices::flash::Flash;
use tm_devices::fw_cfg::{self, DmaMem, FwCfg};
use tm_memory::PhysMem;

use crate::gic::Gic;
use crate::pci::{NoMsi, Pcie};
pub use layout::{FLASH_BLOCK, irq, map, mpidr};
pub use psci::CpuPower;
pub use timer::{CNTFRQ, Timer};
use tm_devices::pl011::Pl011;
use tm_devices::pl031::Pl031;
use tm_devices::pl061;
use tm_devices::virtio::{InputKind, VirtioGpu, VirtioInput};

/// This machine kind, for whoever runs it ([`tm_machine::Machine`], [`tm_machine::Build`]).
pub type Machine = Virt;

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

/// A power state change the machine asks for (every machine kind's).
pub use tm_machine::PowerRequest;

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

    pub fn now(&self) -> u64 {
        (self.clock)()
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

    /// A disk request waits to be taken by the thread that serves the disks.
    pub fn io_waiting(&self) -> bool {
        self.pci.bus.blks().any(|b| b.has_requests(&self.mem))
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
                    a.send(&bytes[..n], &mem, &mut pci::NoMsi);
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
}
