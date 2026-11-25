//! The machine as one x86 processor sees it: what its engine reaches (memory-mapped devices, ports, model-specific
//! registers, CPUID, the time-stamp counter, interrupts), through its seat at the scheduler.

use tm_isa_x86_64::Platform;
use tm_machine::Cpu;

use crate::Q35;
use crate::apic::LAPIC_BASE;

pub struct Port<'a> {
    pub cpu: Cpu<'a, Q35>,
}

impl Port<'_> {
    fn with<R>(&mut self, f: impl FnOnce(&mut Q35) -> R) -> R {
        self.cpu.with(|machine, k| {
            machine.lapic.cur = k;
            f(machine)
        })
    }
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, pa: u64, size: u32) -> u64 {
        self.with(|machine| machine.mmio_read(pa, size))
    }
    fn mmio_write(&mut self, pa: u64, size: u32, v: u64) {
        self.with(|machine| machine.mmio_write(pa, size, v));
        if (LAPIC_BASE..LAPIC_BASE + 0x1000).contains(&pa) {
            self.cpu.own();
        }
    }
    fn io_in(&mut self, port: u16, size: u32) -> u32 {
        self.with(|machine| machine.io_in(port, size))
    }
    fn io_out(&mut self, port: u16, size: u32, v: u32) {
        self.with(|machine| machine.io_out(port, size, v))
    }
    fn tsc(&mut self) -> u64 {
        // (as `Q35::tsc`, without the lock: it is read very often)
        let ns = self.cpu.uptime_ns();
        (ns as u128 * crate::cpuid::TSC_HZ as u128 / 1_000_000_000) as u64
    }
    fn msr_read(&mut self, m: u32) -> Option<u64> {
        self.with(|machine| machine.msr_read(m))
    }
    fn msr_write(&mut self, m: u32, v: u64) -> Option<()> {
        let r = self.with(|machine| machine.msr_write(m, v));
        self.cpu.own();
        r
    }
    fn cr8_read(&mut self) -> u64 {
        self.with(|machine| machine.cr8_read())
    }
    fn cr8_write(&mut self, v: u64) {
        self.with(|machine| machine.cr8_write(v));
        self.cpu.own();
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.with(|machine| machine.cpuid(leaf, subleaf))
    }
    fn random(&mut self) -> u64 {
        self.with(|machine| machine.random())
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        if !self.cpu.hinted() {
            return None;
        }
        let mut machine = self.cpu.seat.lock();
        machine.lapic.cur = self.cpu.k;
        let p = machine.pending_interrupt();
        if p.is_none() {
            // (under the lock: whoever raises one next sets the hint after this)
            self.cpu.unhint();
        }
        p
    }
    fn acknowledge_interrupt(&mut self, v: u8) {
        self.with(|machine| machine.acknowledge_interrupt(v))
    }
}
