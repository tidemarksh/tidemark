//! The machine as one hart sees it: what its engine reaches (memory-mapped devices, the time and the S-mode timer's
//! comparator, SBI, the interrupt lines), through its seat at the scheduler.

use tm_cpu_riscv64::Platform;
use tm_cpu_riscv64::platform::{CallOutcome, csr};
use tm_machine::Cpu;

use crate::{TIMEBASE, Virt};

pub struct Port<'a> {
    pub cpu: Cpu<'a, Virt>,
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        let r = self.cpu.with(|v, k| v.mmio_read(k, addr, size));
        // (a read may change a device's line: the 16550's receive register, a virtio ISR, a PLIC claim)
        self.cpu.own();
        r
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        self.cpu.with(|v, k| v.mmio_write(k, addr, size, value));
        self.cpu.own();
    }
    fn csr_read(&mut self, num: u16) -> Option<u64> {
        match num {
            // (read very often: without the machine's lock)
            csr::TIME => {
                let ns = self.cpu.uptime_ns();
                Some((ns as u128 * TIMEBASE as u128 / 1_000_000_000) as u64)
            }
            csr::STIMECMP if self.cpu.with(|v, _| v.model.sstc()) => {
                Some(self.cpu.with(|v, k| v.harts[k].stimecmp))
            }
            _ => None,
        }
    }
    fn csr_write(&mut self, num: u16, value: u64) -> Option<()> {
        if num != csr::STIMECMP || !self.cpu.with(|v, _| v.model.sstc()) {
            return None;
        }
        self.cpu.with(|v, k| v.harts[k].stimecmp = value);
        self.cpu.own();
        Some(())
    }
    fn sbi(&mut self, a: &mut [u64; 8]) -> CallOutcome {
        let r = self.cpu.with(|v, k| v.sbi(k, a));
        self.cpu.own();
        r
    }
    fn interrupts(&mut self) -> u64 {
        if !self.cpu.hinted() {
            return 0;
        }
        let mut virt = self.cpu.seat.lock();
        let k = self.cpu.k;
        let lines = virt.take_lines(k);
        if lines & virt.harts[k].enabled == 0 {
            // (under the lock: whoever raises one next sets the hint after this)
            self.cpu.unhint();
        }
        lines
    }
    fn enabled(&mut self, sie: u64) {
        self.cpu.with(|v, k| v.harts[k].enabled = sie);
        self.cpu.own();
    }
}
