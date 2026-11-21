//! A backend that executes nothing and records what an instruction would touch: which registers and flags it reads
//! and writes, whether it accesses memory, how control continues, and whether it has semantics at all.

use crate::flags::FlagKind;
use crate::ops::{Bin, Cmp, Cond, FOp, Flow, Helper, Ops, RepCond, Un, VImm, VOp};
use crate::sem;
use iced_x86::{Instruction as Insn, Mnemonic};

#[derive(Default, Clone, Debug)]
pub struct Info {
    pub gpr_use: u16,
    pub gpr_def: u16,
    /// written on some paths only (inside a conditional part of the instruction)
    pub gpr_cdef: u16,
    pub xmm_use: u16,
    pub xmm_def: u16,
    /// reads flags before writing all of them
    pub flags_use: bool,
    /// writes all arithmetic flags unconditionally
    pub flags_kill: bool,
    /// writes flags on some paths only (shift by cl, rep cmps)
    pub flags_cond_write: bool,
    /// reads flags only to carry them into its own flags output (rotates, bit tests, INC/DEC's CF, ...): the flags
    /// before it are needed only if those after it are
    pub flags_merge: bool,
    /// static kind of the record after the instruction, if it ends with an unconditional write
    pub kind: Option<(FlagKind, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowKind {
    Next,
    Jump(u64),
    Branch(u64),
    JumpInd,
    Call(u64),
    CallInd,
    Ret,
    Syscall,
    Stop,
    /// the RET of a callee copied into the caller's region (inlining): on to this return point of the caller, or
    /// leave as a return when the popped address is another
    InlineRet(u64),
}

struct Probe {
    info: Info,
    in_cond: u32,
    written: bool,
}

impl Ops for Probe {
    type V = ();
    type B = ();
    type X = ();
    fn c(&mut self, _: u64) {}
    fn gpr(&mut self, r: usize) {
        self.info.gpr_use |= 1 << r;
    }
    fn set_gpr(&mut self, r: usize, _: ()) {
        self.info.gpr_def |= 1 << r;
        if self.in_cond > 0 {
            self.info.gpr_cdef |= 1 << r;
        }
    }
    fn bin(&mut self, _: Bin, _: (), _: ()) {}
    fn un(&mut self, _: Un, _: ()) {}
    fn sext(&mut self, _: (), _: u32) {}
    fn cmp(&mut self, _: Cmp, _: (), _: ()) {}
    fn not_b(&mut self, _: ()) {}
    fn select(&mut self, _: (), _: (), _: ()) {}
    fn b2v(&mut self, _: ()) {}
    fn load(&mut self, _: (), _: u32) {}
    fn load_w(&mut self, _: (), _: u32) {}
    fn store(&mut self, _: (), _: u32, _: ()) {}
    fn load128(&mut self, _: ()) {}
    fn store128(&mut self, _: (), _: ()) {}
    fn fs_base(&mut self) {}
    fn gs_base(&mut self) {}
    fn set_flags(&mut self, k: FlagKind, size: u32, _: (), _: (), _: (), _: ()) {
        if self.in_cond == 0 {
            self.info.flags_kill = true;
            self.info.kind = Some((k, size));
            self.written = true;
        } else {
            self.info.flags_cond_write = true;
            self.info.kind = None;
        }
    }
    fn cond(&mut self, _: Cond) {
        if !self.written && self.in_cond == 0 {
            self.info.flags_use = true;
        }
    }
    fn carry(&mut self) {
        if !self.written {
            self.info.flags_use = true;
        }
    }
    fn flags(&mut self) {
        if !self.written {
            self.info.flags_use = true;
        }
    }
    fn df(&mut self) {}
    fn set_df(&mut self, _: bool) {}
    fn rflags(&mut self) {
        if !self.written {
            self.info.flags_use = true;
        }
    }
    fn flags_merge(&mut self) {
        if !self.written {
            self.info.flags_merge = true;
        }
    }
    fn carry_merge(&mut self) {
        if !self.written {
            self.info.flags_merge = true;
        }
    }
    fn set_rflags(&mut self, _: ()) {
        self.set_flags(FlagKind::Explicit, 8, (), (), (), ())
    }
    fn xmm(&mut self, r: usize) {
        self.info.xmm_use |= 1 << r;
    }
    fn set_xmm(&mut self, r: usize, _: ()) {
        self.info.xmm_def |= 1 << r;
    }
    fn x_from(&mut self, _: (), _: ()) {}
    fn x_lo(&mut self, _: ()) {}
    fn x_hi(&mut self, _: ()) {}
    fn vop(&mut self, _: VOp, _: (), _: ()) {}
    fn vimm(&mut self, _: VImm, _: (), _: u8) {}
    fn vmask8(&mut self, _: ()) {}
    fn vshuf(&mut self, _: (), _: (), _: u8, _: u32) {}
    fn fop(&mut self, _: FOp, _: (), _: ()) {}
    fn mm(&mut self, _: usize) {}
    fn set_mm(&mut self, _: usize, _: ()) {}
    fn mmx_state(&mut self, _: bool) {}
    fn x87(&mut self, i: &Insn, _: Option<()>) {
        match i.mnemonic() {
            Mnemonic::Fxsave | Mnemonic::Fxsave64 => self.info.xmm_use = 0xffff,
            Mnemonic::Fxrstor | Mnemonic::Fxrstor64 => {
                self.info.xmm_use = 0xffff;
                self.info.xmm_def = 0xffff
            }
            _ => {}
        }
    }
    fn helper(&mut self, _: Helper, _: &[()]) {}
    fn helper_out(&mut self, _: usize) {}
    fn if_then(&mut self, _: (), then: &mut dyn FnMut(&mut Self)) {
        self.in_cond += 1;
        then(self);
        self.in_cond -= 1;
    }
    fn rep_loop(&mut self, _: RepCond, body: &mut dyn FnMut(&mut Self)) {
        self.info.gpr_use |= 1 << 1;
        self.info.gpr_def |= 1 << 1;
        self.in_cond += 1;
        body(self);
        self.in_cond -= 1;
    }
}

pub fn probe(i: &Insn) -> (FlowKind, Info) {
    let mut p = Probe {
        info: Info::default(),
        in_cond: 0,
        written: false,
    };
    let f = sem::exec(&mut p, i);
    let k = match f {
        Flow::Next => FlowKind::Next,
        Flow::Jump(t) => FlowKind::Jump(t),
        Flow::Branch(_, t) => FlowKind::Branch(t),
        Flow::JumpInd(_) => FlowKind::JumpInd,
        Flow::Call(t) => FlowKind::Call(t),
        Flow::CallInd(_) => FlowKind::CallInd,
        Flow::Ret(_) => FlowKind::Ret,
        Flow::Syscall => FlowKind::Syscall,
        Flow::Halt | Flow::Unsupported | Flow::Exception(..) => FlowKind::Stop,
    };
    let mut info = p.info;
    // a result that does not depend on the operand's value (xor r, r; pxor x, x; pcmpeqd x, x ...): the register is
    // written, not read (else it stays live from wherever it was last written, e.g. across a whole loop)
    use iced_x86::{Mnemonic as M, OpKind};
    let same = |a: u32, b: u32| {
        i.op_kind(a) == OpKind::Register
            && i.op_kind(b) == OpKind::Register
            && i.op_register(a) == i.op_register(b)
    };
    match i.mnemonic() {
        M::Xor | M::Sub
            if i.op_count() == 2
                && same(0, 1)
                && i.op0_register().is_gpr()
                && i.op0_register().size() >= 4 =>
        {
            info.gpr_use &= !(1u16 << i.op0_register().full_register().number());
        }
        M::Pxor
        | M::Xorps
        | M::Xorpd
        | M::Psubb
        | M::Psubw
        | M::Psubd
        | M::Psubq
        | M::Pcmpeqb
        | M::Pcmpeqw
        | M::Pcmpeqd
        | M::Pcmpeqq
            if i.op_count() == 2 && same(0, 1) && i.op0_register().is_xmm() =>
        {
            info.xmm_use &= !(1u16 << (i.op0_register().number() & 15));
        }
        M::Vpxor
        | M::Vxorps
        | M::Vxorpd
        | M::Vpsubb
        | M::Vpsubw
        | M::Vpsubd
        | M::Vpsubq
        | M::Vpcmpeqb
        | M::Vpcmpeqw
        | M::Vpcmpeqd
        | M::Vpcmpeqq
            if i.op_count() == 3 && same(1, 2) && i.op1_register().is_xmm() =>
        {
            info.xmm_use &= !(1u16 << (i.op1_register().number() & 15));
        }
        _ => {}
    }
    (k, info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Decoder, DecoderOptions};

    /// The CPU the machine presents has no CET (CR4.CET cannot be set): RDSSP and ENDBR are NOPs, as are the
    /// multi-byte NOP forms. None may read or write a register, the flags or memory.
    #[test]
    fn nop_forms_touch_nothing() {
        assert_eq!(crate::arch::cr4::ALLOWED & (1 << 23), 0); // CR4.CET
        for b in [
            &b"\xf3\x0f\x1e\xc8"[..],
            b"\xf3\x48\x0f\x1e\xc8",
            b"\xf3\x49\x0f\x1e\xc8",
            b"\xf3\x0f\x1e\xfa",
            b"\xf3\x0f\x1e\xfb",
            b"\x0f\x1e\xc0",
            b"\x0f\x1e\x00",
            b"\xf3\x0f\x1e\xc0",
            b"\xf3\x0f\x1e\x00",
            b"\x0f\x1f\xc0",
            b"\x0f\x1f\x00",
            b"\x66\x0f\x1f\x84\x00\x00\x00\x00\x00",
            b"\xf3\x0f\x1f\xc0",
            b"\x0f\x1f\xc8",
        ] {
            let i = Decoder::with_ip(64, b, 0x1000, DecoderOptions::NONE).decode();
            assert!(!i.is_invalid(), "iced-x86 rejected {:02x?}", b);
            assert_eq!(i.len(), b.len(), "{:02x?}", b);
            let (flow, info) = probe(&i);
            assert!(
                matches!(flow, FlowKind::Next),
                "{:02x?} {:?}",
                b,
                i.mnemonic()
            );
            assert_eq!(
                (
                    info.gpr_use,
                    info.gpr_def,
                    info.xmm_use,
                    info.xmm_def,
                    info.flags_use,
                    info.flags_kill
                ),
                (0, 0, 0, 0, false, false),
                "{:02x?}",
                b
            );
        }
    }
}
