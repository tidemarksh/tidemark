//! The machine as one AArch64 processor sees it: what its engine reaches (memory-mapped devices, the system registers
//! the machine provides, PSCI through HVC, the interrupt lines), through its seat at the scheduler.

use tm_isa_aarch64::Platform;
use tm_isa_aarch64::platform::{Call, CallOutcome, SysReg};
use tm_machine::Cpu;

use crate::{CNTFRQ, Virt};

pub struct Port<'a> {
    pub cpu: Cpu<'a, Virt>,
}

/// CNTFRQ_EL0, CNTPCT_EL0, CNTVCT_EL0: read without the machine's lock (they are read very often).
const fn counter_reg(op2: u32) -> SysReg {
    SysReg::new(3, 3, 14, 0, op2)
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        let r = self.cpu.with(|v, k| v.mmio_read(k, addr, size));
        // (a read may change a device's line: the PL011's receive register, a virtio ISR)
        self.cpu.own();
        r
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        self.cpu.with(|v, k| v.mmio_write(k, addr, size, value));
        self.cpu.own();
    }
    fn sysreg_read(&mut self, reg: SysReg) -> Option<u64> {
        if reg == counter_reg(0) {
            return Some(CNTFRQ);
        }
        if reg == counter_reg(1) || reg == counter_reg(2) {
            let ns = self.cpu.uptime_ns();
            return Some((ns as u128 * CNTFRQ as u128 / 1_000_000_000) as u64);
        }
        let r = self.cpu.with(|v, k| v.sysreg_read(k, reg));
        self.cpu.own();
        r
    }
    fn sysreg_write(&mut self, reg: SysReg, value: u64) -> Option<()> {
        let r = self.cpu.with(|v, k| v.sysreg_write(k, reg, value));
        self.cpu.own();
        r
    }
    fn call(&mut self, kind: Call, imm: u16, x: &mut [u64; 31]) -> CallOutcome {
        if kind != Call::Hvc || imm != 0 {
            return CallOutcome::Undefined;
        }
        self.cpu.with(|v, k| v.psci(k, x))
    }
    fn irq_pending(&mut self) -> bool {
        if !self.cpu.hinted() {
            return false;
        }
        let mut virt = self.cpu.seat.lock();
        let k = self.cpu.k;
        let (irq, fiq) = (virt.irq_pending(k), virt.fiq_pending(k));
        if !irq && !fiq {
            // (under the lock: whoever raises one next sets the hint after this)
            self.cpu.unhint();
        }
        irq
    }
    fn fiq_pending(&mut self) -> bool {
        if !self.cpu.hinted() {
            return false;
        }
        self.cpu.seat.lock().fiq_pending(self.cpu.k)
    }
}
