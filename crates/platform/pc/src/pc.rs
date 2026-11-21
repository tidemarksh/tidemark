//! The minimal PC: local APIC and I/O APIC, a 16550A serial port, the CMOS RTC, the PCI configuration ports with a
//! host bridge and a virtio disk, the ACPI sleep and reset registers. `Pc` is the machine side of
//! `tm_isa_x86_64::Platform`. The local APICs are per vCPU; a vCPU reaches the machine through its port in
//! `tm-vmm`.

use crate::apic::{IOAPIC_BASE, Ioapic, LAPIC_BASE, Lapics};
use crate::cpuid::{self, TSC_HZ};
use tm_devices::rtc::Rtc;
use tm_devices::uart::Uart;
use tm_devices::virtio::VirtioBlk;
use tm_devices::{Disk, Msi};
use tm_isa_x86_64::Platform;
use tm_isa_x86_64::sys::msr;
use tm_memory::PhysMem;

pub const COM1: u16 = 0x3f8;
pub const COM1_IRQ: usize = 4;
/// ACPI hardware-reduced sleep control / status registers (I/O ports, FADT)
pub const ACPI_SLEEP_CTL: u16 = 0x600;
pub const ACPI_SLEEP_STS: u16 = 0x601;
/// ACPI reset register (FADT RESET_REG) and its value
pub const ACPI_RESET: u16 = 0x602;
pub const ACPI_RESET_VALUE: u8 = 0x06;

/// What the machine needs from where it runs (Node, a browser Worker, a native test program).
pub trait Host: Send {
    /// A monotonic clock (ns), callable from any thread (the time-stamp counter is read without the machine).
    fn clock(&self) -> std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;
    /// wall-clock time (ns since 1970)
    fn wall_ns(&mut self) -> u64;
    fn console_out(&mut self, b: &[u8]);
    /// console input available now (does not block)
    fn console_in(&mut self, buf: &mut [u8]) -> usize;
    fn random(&mut self) -> u64;
}

impl Msi for Lapics {
    fn msi(&mut self, addr: u32, data: u32) {
        Lapics::msi(self, addr, data)
    }
}

/// What the guest asked of the machine as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerRequest {
    Off,
    Reset,
}

pub struct Pc {
    pub host: Box<dyn Host>,
    pub mem: PhysMem,
    pub lapic: Lapics,
    pub ioapic: Ioapic,
    pub uart: Uart,
    pub rtc: Rtc,
    pub blk: Option<(VirtioBlk, Box<dyn Disk>)>,
    pci_addr: u32,
    /// guest time (ns since boot)
    pub now: u64,
    pub clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    pub boot_host_ns: u64,
    pub power: Option<PowerRequest>,
    /// ports the guest touched that the machine does not have
    pub unknown_ports: Vec<u16>,
}

/// configuration space of the host bridge at 00:00.0 (class 06 00: Linux's check that type-1 configuration access
/// works looks for one on bus 0 when there is no DMI table)
fn host_bridge_cfg(reg: u32) -> u32 {
    match reg {
        0x00 => 0x0008_1b36, // vendor 1b36 (Red Hat), device 0008 (PCIe host bridge)
        0x04 => 0x0000_0006,
        0x08 => 0x0600_0000, // class 06 00, revision 0
        0x0c => 0x0000_0000,
        0x2c => 0x1100_1af4,
        _ => 0,
    }
}

impl Pc {
    /// (`cpus`: the number of processors, each with its local APIC)
    pub fn new(
        host: Box<dyn Host>,
        mem: PhysMem,
        cpus: usize,
        disk: Option<(u64, Box<dyn Disk>)>,
    ) -> Pc {
        let clock = host.clock();
        let boot_host_ns = clock();
        Pc {
            clock,
            host,
            mem,
            lapic: Lapics::new(cpus),
            ioapic: Ioapic::new(),
            uart: Uart::new(),
            rtc: Rtc::new(),
            blk: disk.map(|(bytes, d)| (VirtioBlk::new(bytes), d)),
            pci_addr: 0,
            now: 0,
            boot_host_ns,
            power: None,
            unknown_ports: Vec::new(),
        }
    }

    /// update the guest clock
    pub fn tick(&mut self) {
        self.now = (self.clock)() - self.boot_host_ns;
    }
    pub fn tsc_now(&self) -> u64 {
        (self.now as u128 * TSC_HZ as u128 / 1_000_000_000) as u64
    }
    /// the serial line to the I/O APIC
    fn update_irqs(&mut self) {
        let u = self.uart.irq();
        self.ioapic.set_line(COM1_IRQ, u, &mut self.lapic);
        for v in std::mem::take(&mut self.lapic.cur().eoi_level) {
            self.ioapic.eoi(v, &mut self.lapic);
        }
    }

    /// Timers, console input, console output. Returns the guest time (ns) at which a timer next needs attention.
    pub fn poll(&mut self) -> Option<u64> {
        self.tick();
        let mut buf = [0u8; 256];
        let n = self.host.console_in(&mut buf);
        if n > 0 {
            self.uart.push_input(&buf[..n]);
        }
        if !self.uart.out.is_empty() {
            let o = std::mem::take(&mut self.uart.out);
            self.host.console_out(&o);
        }
        let t = self.tsc_now();
        let mut next: Option<u64> = None;
        for k in 0..self.lapic.v.len() {
            let nk = self.lapic.v[k].poll_timer(self.now, t);
            self.lapic.v[k].next_ns = nk.unwrap_or(u64::MAX);
            if let Some(n) = nk {
                next = Some(next.map_or(n, |m: u64| m.min(n)));
            }
            // (a timer that fired is an interrupt for that processor like any other)
            if self.lapic.v[k].pending().is_some() {
                self.lapic.woken |= 1 << k;
            }
        }
        self.update_irqs();
        next
    }

    fn unknown_port(&mut self, port: u16) {
        if !self.unknown_ports.contains(&port) && self.unknown_ports.len() < 64 {
            self.unknown_ports.push(port);
        }
    }

    fn pci_read(&mut self, addr: u32, off: u32, size: u32) -> u32 {
        if addr & 0x8000_0000 == 0 {
            return u32::MAX;
        }
        let bus = (addr >> 16) & 0xff;
        let dev = (addr >> 11) & 0x1f;
        let func = (addr >> 8) & 7;
        let reg = (addr & 0xfc) + off;
        let v = match (bus, dev, func, &mut self.blk) {
            (0, 0, 0, _) => host_bridge_cfg(reg & !3),
            (0, 1, 0, Some((b, _))) => b.cfg_read(reg & !3),
            _ => u32::MAX,
        };
        let sh = (reg & 3) * 8;
        let m = if size == 4 {
            u32::MAX
        } else {
            (1u32 << (size * 8)) - 1
        };
        (v >> sh) & m
    }
    fn pci_write(&mut self, addr: u32, off: u32, size: u32, v: u32) {
        if addr & 0x8000_0000 == 0 {
            return;
        }
        let bus = (addr >> 16) & 0xff;
        let dev = (addr >> 11) & 0x1f;
        let func = (addr >> 8) & 7;
        let reg = (addr & 0xfc) + off;
        if let (0, 1, 0, Some((b, _))) = (bus, dev, func, &mut self.blk) {
            b.cfg_write(reg, size, v);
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
        if let Some((b, _)) = &mut self.blk {
            if let Some(v) = b.mmio_read(pa, size) {
                return v;
            }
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
        if let Some((b, disk)) = &mut self.blk {
            if b.mmio_write(pa, size, v, &mut self.lapic) {
                // a queue notification: the requests run now, between two guest instructions
                if b.notify_pending {
                    b.process(&self.mem, disk.as_mut(), &mut self.lapic);
                }
            }
        }
    }
    fn io_in(&mut self, port: u16, size: u32) -> u32 {
        match port {
            COM1..=0x3ff => {
                let v = self.uart.read(port - COM1) as u32;
                self.update_irqs();
                v
            }
            0x70 | 0x71 => {
                let unix = self.host.wall_ns() / 1_000_000_000;
                self.rtc.read(port, unix) as u32
            }
            0xcf8 => self.pci_addr,
            0xcfc..=0xcff => {
                let a = self.pci_addr;
                self.pci_read(a, (port - 0xcfc) as u32, size)
            }
            ACPI_SLEEP_STS | ACPI_SLEEP_CTL => 0,
            _ => {
                self.unknown_port(port);
                u32::MAX >> (32 - 8 * size)
            }
        }
    }
    fn io_out(&mut self, port: u16, size: u32, v: u32) {
        match port {
            COM1..=0x3ff => {
                self.uart.write(port - COM1, v as u8);
                self.update_irqs();
            }
            0x70 | 0x71 => self.rtc.write(port, v as u8),
            0xcf8 if size == 4 => self.pci_addr = v,
            0xcf8..=0xcfb => {}
            0xcfc..=0xcff => {
                let a = self.pci_addr;
                self.pci_write(a, (port - 0xcfc) as u32, size, v)
            }
            ACPI_SLEEP_CTL => {
                // SLP_EN (bit 5) with SLP_TYP 5 (S5): power off
                if v & 0x20 != 0 && (v >> 2) & 7 == 5 {
                    self.power = Some(PowerRequest::Off);
                }
            }
            // write-1-to-clear wake status: nothing to clear
            ACPI_SLEEP_STS => {}
            ACPI_RESET => {
                if v as u8 == ACPI_RESET_VALUE {
                    self.power = Some(PowerRequest::Reset);
                }
            }
            0x80 => {}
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
        self.lapic.cur().pending()
    }
    fn acknowledge_interrupt(&mut self, v: u8) {
        self.lapic.cur().ack(v);
    }
}
