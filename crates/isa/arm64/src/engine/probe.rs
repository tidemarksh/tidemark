//! What an instruction does, found by running its meaning (`crate::sem`) on a backend that records instead of
//! computing: where control goes, which registers it reads and writes, whether it reaches memory. The translating
//! engine uses it to find a function's code and to plan which registers its blocks keep in wasm locals.

use crate::mem::Priv;
use crate::ops::{Barrier, Bin, Cmp, Flow, Ops, Un, W};

/// Bits of the register masks: X0..X30 are bits 0..30.
pub const SP: u64 = 1 << 31;
/// the flags (NZCV)
pub const FLAGS: u64 = 1 << 32;
/// every register and the flags
pub const ALL: u64 = (1 << 33) - 1;

/// Where control goes after an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Next,
    Branch(u64),
    CondBranch(u64),
    Call(u64),
    CallInd,
    Jump,
    Ret,
    /// run by the reference (system instructions, floating point and SIMD)
    Other,
    Undefined,
}

#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub kind: Kind,
    /// registers read (before they are written)
    pub uses: u64,
    /// registers written
    pub defs: u64,
    /// the instruction reads or writes memory
    pub memory: bool,
    pub stores: bool,
}

impl Info {
    /// The translating engine leaves the instruction to the reference.
    pub fn terminal(&self) -> bool {
        matches!(self.kind, Kind::Other | Kind::Undefined)
    }
}

#[derive(Default)]
struct Probe {
    uses: u64,
    defs: u64,
    memory: bool,
    stores: bool,
}

impl Probe {
    fn read(&mut self, bit: u64) {
        // (a register written earlier by the same instruction is not read from before it)
        self.uses |= bit & !self.defs;
    }
}

impl Ops for Probe {
    type V = ();
    type B = ();

    fn c(&mut self, _v: u64) {}
    fn x(&mut self, r: u32) {
        self.read(1 << r);
    }
    fn set_x(&mut self, r: u32, _v: ()) {
        self.defs |= 1 << r;
    }
    fn sp(&mut self) {
        self.read(SP);
    }
    fn set_sp(&mut self, _v: ()) {
        self.defs |= SP;
    }
    fn sp_base(&mut self) {
        self.read(SP);
    }
    fn bin(&mut self, _op: Bin, _w: W, _a: (), _b: ()) {}
    fn un(&mut self, _op: Un, _w: W, _a: ()) {}
    fn sext(&mut self, _a: (), _bits: u32) {}
    fn cmp(&mut self, _op: Cmp, _a: (), _b: ()) {}
    fn select(&mut self, _c: (), _a: (), _b: ()) {}
    fn cond(&mut self, _cc: u32) {
        self.read(FLAGS);
    }
    fn nzcv(&mut self) {
        self.read(FLAGS);
    }
    fn set_nzcv(&mut self, _v: ()) {
        self.defs |= FLAGS;
    }
    fn carry(&mut self) {
        self.read(FLAGS);
    }
    fn add_flags(&mut self, _w: W, _a: (), _b: (), _carry_in: ()) {
        self.defs |= FLAGS;
    }
    fn logic_flags(&mut self, _w: W, _r: ()) {
        self.defs |= FLAGS;
    }
    fn load(&mut self, _addr: (), _size: u32, _p: Priv, _aligned: bool) {
        self.memory = true;
    }
    fn store(&mut self, _addr: (), _size: u32, _v: (), _p: Priv, _aligned: bool) {
        self.memory = true;
        self.stores = true;
    }
    fn load_exclusive(&mut self, _addr: (), _size: u32, _pair: bool) -> ((), ()) {
        self.memory = true;
        ((), ())
    }
    fn store_exclusive(&mut self, _addr: (), _size: u32, _pair: bool, _lo: (), _hi: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn clear_exclusive(&mut self) {}
    fn barrier(&mut self, _b: Barrier) {}
}

/// Where a system register read by translated code is: a word of the context block (copied in before translated
/// code runs: translated code does not change it), a constant, or the flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysSrc {
    Ctx(u64),
    Const(u64),
    Nzcv,
}

/// The system instructions translated code does itself (the rest are left to the reference).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysOp {
    /// a hint the processor does not have, or that does nothing here (all but WFI)
    Nop,
    /// MRS Xt
    Mrs { rt: u32, src: SysSrc },
    /// DC ZVA Xt
    DcZva { rt: u32 },
}

/// What translated code at EL0 (`el0`) or EL1 does with the system instruction `i`, if it does it itself. (The
/// reference's checks that depend on more than the level, such as SCTLR_EL1's bits for EL0, keep an instruction
/// with the reference; SP_EL0 is read only with SP_EL1 in use, as translated code at EL1 runs.)
pub fn sys_op(i: u32, el0: bool) -> Option<SysOp> {
    use super::rt::ctx;
    use crate::sys::reg::*;
    // hints: all but WFI (CRm 0, op2 3)
    if i & 0xffff_f01f == 0xd503_201f {
        return (i != 0xd503_207f).then_some(SysOp::Nop);
    }
    // DC ZVA (SYS #3, C7, C4, #1): EL0 depends on SCTLR_EL1.DZE
    if i & 0xffff_ffe0 == 0xd50b_7420 {
        return (!el0).then_some(SysOp::DcZva { rt: i & 31 });
    }
    // MRS
    if i & 0xfff0_0000 == 0xd530_0000 {
        let reg = crate::platform::SysReg(((i >> 5) & 0xffff) as u16);
        let rt = i & 31;
        let src = match reg {
            NZCV => SysSrc::Nzcv,
            TPIDR_EL0 => SysSrc::Ctx(ctx::TPIDR_EL0),
            TPIDRRO_EL0 => SysSrc::Ctx(ctx::TPIDRRO_EL0),
            _ if el0 => return None,
            SP_EL0 => SysSrc::Ctx(ctx::SP_EL0),
            TPIDR_EL1 => SysSrc::Ctx(ctx::TPIDR_EL1),
            DAIF => SysSrc::Ctx(ctx::DAIF),
            CURRENT_EL => SysSrc::Const(1 << 2),
            CTR_EL0 => SysSrc::Const(crate::sys::CTR),
            DCZID_EL0 => SysSrc::Const(crate::sys::DCZID),
            _ => return None,
        };
        return Some(SysOp::Mrs { rt, src });
    }
    None
}

/// What the instruction `i` at `pc` does, in code that runs at EL0 (`el0`) or EL1.
pub fn probe(i: u32, pc: u64, el0: bool) -> Info {
    if let Some(op) = sys_op(i, el0) {
        let reg = |r: u32| if r == 31 { 0 } else { 1u64 << r };
        let (uses, defs, memory) = match op {
            SysOp::Nop => (0, 0, false),
            SysOp::Mrs { rt, src } => (if src == SysSrc::Nzcv { FLAGS } else { 0 }, reg(rt), false),
            SysOp::DcZva { rt } => (reg(rt), 0, true),
        };
        return Info {
            kind: Kind::Next,
            uses,
            defs,
            memory,
            stores: memory,
        };
    }
    let mut p = Probe::default();
    let kind = if crate::step::is_fp_simd(i) {
        Kind::Other
    } else {
        match crate::sem::exec(&mut p, i, pc) {
            Flow::Next => Kind::Next,
            Flow::Branch(t) => Kind::Branch(t),
            Flow::CondBranch((), t) => Kind::CondBranch(t),
            Flow::Call(t) => Kind::Call(t),
            Flow::CallInd(()) => Kind::CallInd,
            Flow::Jump(()) => Kind::Jump,
            Flow::Ret(()) => Kind::Ret,
            Flow::Other => Kind::Other,
            Flow::Undefined => Kind::Undefined,
        }
    };
    if matches!(kind, Kind::Other | Kind::Undefined) {
        return Info {
            kind,
            uses: 0,
            defs: 0,
            memory: false,
            stores: false,
        };
    }
    Info {
        kind,
        uses: p.uses,
        defs: p.defs,
        memory: p.memory,
        stores: p.stores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_registers() {
        // add x0, x1, x2
        let i = probe(0x8b02_0020, 0x1000, false);
        assert_eq!(i.kind, Kind::Next);
        assert_eq!((i.uses, i.defs), (0b110, 0b1));
        // bl #+8
        let i = probe(0x9400_0002, 0x1000, false);
        assert_eq!(i.kind, Kind::Call(0x1008));
        assert_eq!(i.defs, 1 << 30);
        // ret
        assert_eq!(probe(0xd65f_03c0, 0x1000, false).kind, Kind::Ret);
        // b.ne #-4 reads the flags
        let i = probe(0x54ff_ffe1, 0x1000, false);
        assert_eq!(i.kind, Kind::CondBranch(0xffc));
        assert_eq!(i.uses, FLAGS);
        // cmp x0, #1 (subs xzr, x0, #1)
        let i = probe(0xf100_041f, 0x1000, false);
        assert_eq!((i.uses, i.defs), (1, FLAGS));
        // ldp x29, x30, [sp], #16
        let i = probe(0xa8c1_7bfd, 0x1000, false);
        assert!(i.memory && !i.stores);
        assert_eq!(i.defs, (1 << 29) | (1 << 30) | SP);
        // msr: the reference's
        assert_eq!(probe(0xd518_1000, 0x1000, false).kind, Kind::Other);
        // fadd d0, d1, d2
        assert_eq!(probe(0x1e62_2820, 0x1000, false).kind, Kind::Other);
        // paciasp, bti c: nothing; wfi: the reference's
        assert_eq!(probe(0xd503_233f, 0x1000, false).kind, Kind::Next);
        assert_eq!(probe(0xd503_245f, 0x1000, false).kind, Kind::Next);
        assert_eq!(probe(0xd503_207f, 0x1000, false).kind, Kind::Other);
        // mrs x0, sp_el0: at EL1 only
        assert_eq!(probe(0xd538_4100, 0x1000, false).defs, 1);
        assert_eq!(probe(0xd538_4100, 0x1000, true).kind, Kind::Other);
        // dc zva, x1
        assert!(probe(0xd50b_7421, 0x1000, false).stores);
    }
}
