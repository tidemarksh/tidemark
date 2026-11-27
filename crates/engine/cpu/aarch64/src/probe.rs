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
    /// done by the reference, called from translated code: it reads and writes the registers in the context block
    /// (as a call does)
    pub syncs: bool,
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
    /// the reference reads it, called from translated code
    Runtime,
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
    /// a write to DAIF: DAIFSet (0), DAIFClr (1) with these bits, or MSR DAIF, Xt (2)
    Daif { op: u32, bits: u32, rt: u32 },
    /// MSR <reg>, Xt at EL1, of a register whose write changes neither the translation nor the stack pointer in
    /// use: the reference writes it, called from translated code (`machine`: the timer's or the GIC's, after which
    /// the interrupts are looked at)
    Msr { rt: u32, machine: bool },
}

/// What translated code at EL0 (`el0`) or EL1 does with the system instruction `i`, if it does it itself. (The
/// reference's checks that depend on more than the level, such as SCTLR_EL1's bits for EL0, keep an instruction
/// with the reference; SP_EL0 is read only with SP_EL1 in use, as translated code at EL1 runs.)
pub fn sys_op(i: u32, el0: bool) -> Option<SysOp> {
    use crate::engine::rt::ctx;
    use crate::sys::reg::*;
    // hints: all but WFI (CRm 0, op2 3)
    if i & 0xffff_f01f == 0xd503_201f {
        return (i != 0xd503_207f).then_some(SysOp::Nop);
    }
    // DC ZVA (SYS #3, C7, C4, #1): at EL0 the runtime checks SCTLR_EL1.DZE
    if i & 0xffff_ffe0 == 0xd50b_7420 {
        return Some(SysOp::DcZva { rt: i & 31 });
    }
    // cache maintenance, at EL1 (caches are not modelled; IC tells of code that may have changed, which the
    // translating engine sees anyway): DC CVAC, CVAU, CIVAC, IC IVAU, DC IVAC, ISW, CSW, CISW, IC IALLUIS, IALLU
    if !el0 && i & 0xfff8_0000 == 0xd508_0000 {
        let (op1, crn, crm, op2) = ((i >> 16) & 7, (i >> 12) & 15, (i >> 8) & 15, (i >> 5) & 7);
        if matches!(
            (op1, crn, crm, op2),
            (3, 7, 10, 1)
                | (3, 7, 11, 1)
                | (3, 7, 14, 1)
                | (3, 7, 5, 1)
                | (0, 7, 6, 1)
                | (0, 7, 6, 2)
                | (0, 7, 10, 2)
                | (0, 7, 14, 2)
        ) || (matches!((op1, crn, crm, op2), (0, 7, 1, 0) | (0, 7, 5, 0)) && i & 31 == 31)
        {
            return Some(SysOp::Nop);
        }
    }
    // DAIFSet, DAIFClr; MSR DAIF, Xt (at EL1: EL0 depends on SCTLR_EL1.UMA)
    if !el0 && i & 0xffff_f0df == 0xd503_40df {
        let op = if (i >> 5) & 1 == 0 { 0 } else { 1 };
        return Some(SysOp::Daif {
            op,
            bits: ((i >> 8) & 15) << 6,
            rt: 31,
        });
    }
    if !el0 && i & 0xffff_ffe0 == 0xd51b_4220 {
        return Some(SysOp::Daif {
            op: 2,
            bits: 0,
            rt: i & 31,
        });
    }
    // MSR at EL1
    if !el0 && i & 0xfff0_0000 == 0xd510_0000 {
        let reg = crate::platform::SysReg(((i >> 5) & 0xffff) as u16);
        let machine = crate::sys::machine_reg(reg);
        return (machine
            || matches!(
                reg,
                SPSR_EL1
                    | ELR_EL1
                    | SP_EL0
                    | TPIDR_EL0
                    | TPIDRRO_EL0
                    | TPIDR_EL1
                    | CONTEXTIDR_EL1
                    | VBAR_EL1
            ))
        .then_some(SysOp::Msr {
            rt: i & 31,
            machine,
        });
    }
    // MRS
    if i & 0xfff0_0000 == 0xd530_0000 {
        let reg = crate::platform::SysReg(((i >> 5) & 0xffff) as u16);
        let rt = i & 31;
        let src = match reg {
            NZCV => SysSrc::Nzcv,
            TPIDR_EL0 => SysSrc::Ctx(ctx::TPIDR_EL0),
            TPIDRRO_EL0 => SysSrc::Ctx(ctx::TPIDRRO_EL0),
            _ if el0 => SysSrc::Runtime,
            SP_EL0 => SysSrc::Ctx(ctx::SP_EL0),
            TPIDR_EL1 => SysSrc::Ctx(ctx::TPIDR_EL1),
            DAIF => SysSrc::Ctx(ctx::DAIF),
            CURRENT_EL => SysSrc::Const(1 << 2),
            CTR_EL0 => SysSrc::Const(crate::sys::CTR),
            DCZID_EL0 => SysSrc::Const(crate::sys::DCZID),
            _ => SysSrc::Runtime,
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
            SysOp::Daif { rt, .. } | SysOp::Msr { rt, .. } => (reg(rt), 0, false),
        };
        return Info {
            kind: Kind::Next,
            uses,
            defs,
            memory,
            stores: memory,
            syncs: false,
        };
    }
    // floating point and SIMD: the reference's, called from translated code
    if crate::step::is_fp_simd(i) {
        return Info {
            kind: Kind::Next,
            uses: ALL,
            defs: ALL,
            memory: true,
            stores: true,
            syncs: true,
        };
    }
    let mut p = Probe::default();
    let kind = {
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
            syncs: false,
        };
    }
    Info {
        kind,
        uses: p.uses,
        defs: p.defs,
        memory: p.memory,
        stores: p.stores,
        syncs: false,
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
        // fadd d0, d1, d2: the reference's, called from translated code
        let i = probe(0x1e62_2820, 0x1000, false);
        assert!(i.kind == Kind::Next && i.syncs);
        // paciasp, bti c: nothing; wfi: the reference's
        assert_eq!(probe(0xd503_233f, 0x1000, false).kind, Kind::Next);
        assert_eq!(probe(0xd503_245f, 0x1000, false).kind, Kind::Next);
        assert_eq!(probe(0xd503_207f, 0x1000, false).kind, Kind::Other);
        // mrs x0, sp_el0: at EL1 only
        assert_eq!(probe(0xd538_4100, 0x1000, false).defs, 1);
        // ... and at EL0 the reference's read, called from translated code
        assert_eq!(probe(0xd538_4100, 0x1000, true).kind, Kind::Next);
        assert_eq!(
            sys_op(0xd538_4100, true),
            Some(SysOp::Mrs {
                rt: 0,
                src: SysSrc::Runtime
            })
        );
        // msr daifset, #2; msr daifclr, #2; msr daif, x3
        assert_eq!(
            sys_op(0xd503_42df, false),
            Some(SysOp::Daif {
                op: 0,
                bits: 0x80,
                rt: 31
            })
        );
        assert_eq!(
            sys_op(0xd503_42ff, false),
            Some(SysOp::Daif {
                op: 1,
                bits: 0x80,
                rt: 31
            })
        );
        assert_eq!(
            sys_op(0xd51b_4223, false),
            Some(SysOp::Daif {
                op: 2,
                bits: 0,
                rt: 3
            })
        );
        assert_eq!(sys_op(0xd503_42df, true), None);
        // msr ttbr0_el1, x0: the reference's
        assert_eq!(probe(0xd518_2000, 0x1000, false).kind, Kind::Other);
        // msr elr_el1, x21 and msr cntv_ctl_el0, x1 at EL1; not at EL0
        assert_eq!(
            sys_op(0xd518_4035, false),
            Some(SysOp::Msr {
                rt: 21,
                machine: false
            })
        );
        assert_eq!(
            sys_op(0xd51b_e321, false),
            Some(SysOp::Msr {
                rt: 1,
                machine: true
            })
        );
        assert_eq!(sys_op(0xd518_4035, true), None);
        // msr spsel, #1 and msr sctlr_el1: the reference's
        assert_eq!(sys_op(0xd518_1000, false), None);
        // dc zva, x1
        assert!(probe(0xd50b_7421, 0x1000, false).stores);
    }
}
