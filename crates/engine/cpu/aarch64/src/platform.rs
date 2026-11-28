//! What a processor needs from the machine around it.

/// A system register by its encoding in MRS and MSR: op0 (2 bits), op1 (3), CRn (4), CRm (4), op2 (3), as bits 20..5
/// of those instructions hold them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SysReg(pub u16);

impl SysReg {
    pub const fn new(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> SysReg {
        SysReg(((op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2) as u16)
    }
    pub fn op0(self) -> u32 {
        (self.0 >> 14) as u32
    }
    pub fn op1(self) -> u32 {
        (self.0 >> 11) as u32 & 7
    }
    pub fn crn(self) -> u32 {
        (self.0 >> 7) as u32 & 15
    }
    pub fn crm(self) -> u32 {
        (self.0 >> 3) as u32 & 15
    }
    pub fn op2(self) -> u32 {
        self.0 as u32 & 7
    }
}

/// HVC or SMC: how the guest calls the firmware (PSCI).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Hvc,
    Smc,
}

/// What a firmware call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    /// answered in X0..X3: the processor goes on after the call
    Done,
    /// not a call the machine answers: the instruction is undefined
    Undefined,
    /// the processor turns itself off (PSCI CPU_OFF)
    Off,
}

pub trait Platform {
    /// Device memory: an access of `size` bytes (1, 2, 4, 8) at a physical address that is not RAM.
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64;
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64);

    /// A system register the machine provides (the generic timer's and counter's, the GIC CPU interface's):
    /// `None` when the machine has no such register (the processor then decides).
    fn sysreg_read(&mut self, reg: SysReg) -> Option<u64>;
    fn sysreg_write(&mut self, reg: SysReg, value: u64) -> Option<()>;

    /// HVC or SMC with `imm`, at EL1 (the machine has no EL2 or EL3: it is the firmware's interface, PSCI). The
    /// call reads its arguments from X0..X3 and writes its results there.
    fn call(&mut self, kind: Call, imm: u16, x: &mut [u64; 31]) -> CallOutcome;

    /// The interrupt lines of this processor (from the GIC's CPU interface), as levels.
    fn irq_pending(&mut self) -> bool;
    fn fiq_pending(&mut self) -> bool;

    /// The operating system is outside the processor (the program product's kernel, in wasm): the processor runs
    /// EL0 only; an exception it takes to EL1 is not run there but ends the run ([`crate::user`]). The answer does
    /// not change while the processor exists.
    fn user_only(&self) -> bool {
        false
    }
}
