//! SSE / SSE2 semantics (legacy encoding) written against `Ops`, and the dispatch to x87.

use crate::flags::FlagKind;
use crate::ops::{Bin, Cmp, FOp, Flow, Helper, Ops, Un, VImm, VOp};
use crate::sem::{Loc, ea, get_reg, loc, op_size, put_reg};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

pub(crate) fn xreg(r: Register) -> usize {
    r.full_register().number()
}

/// 128-bit source operand (register or 16-byte memory)
pub(crate) fn src128<O: Ops>(o: &mut O, i: &Instruction, n: u32) -> O::X {
    match i.op_kind(n) {
        OpKind::Register => o.xmm(xreg(i.op_register(n))),
        _ => {
            let a = ea(o, i);
            match i.memory_size().size() {
                16 => o.load128(a),
                8 => {
                    let lo = o.load(a, 8);
                    let z = o.c(0);
                    o.x_from(lo, z)
                }
                4 => {
                    let lo = o.load(a, 4);
                    let z = o.c(0);
                    o.x_from(lo, z)
                }
                s => {
                    let lo = o.load(a, s as u32);
                    let z = o.c(0);
                    o.x_from(lo, z)
                }
            }
        }
    }
}

/// low 64 bits of a source operand (register's low lane or 8-byte memory)
fn src64<O: Ops>(o: &mut O, i: &Instruction, n: u32) -> O::V {
    match i.op_kind(n) {
        OpKind::Register => {
            let x = o.xmm(xreg(i.op_register(n)));
            o.x_lo(x)
        }
        _ => {
            let a = ea(o, i);
            o.load(a, 8)
        }
    }
}

fn src32<O: Ops>(o: &mut O, i: &Instruction, n: u32) -> O::V {
    match i.op_kind(n) {
        OpKind::Register => {
            let x = o.xmm(xreg(i.op_register(n)));
            let l = o.x_lo(x);
            let m = o.c(0xffff_ffff);
            o.bin(Bin::And, l, m)
        }
        _ => {
            let a = ea(o, i);
            o.load(a, 4)
        }
    }
}

fn dst128<O: Ops>(o: &mut O, i: &Instruction, v: O::X) {
    match i.op_kind(0) {
        OpKind::Register => o.set_xmm(xreg(i.op_register(0)), v),
        _ => {
            let a = ea(o, i);
            o.store128(a, v)
        }
    }
}

fn set_lo64<O: Ops>(o: &mut O, r: usize, v: O::V) {
    let x = o.xmm(r);
    let hi = o.x_hi(x);
    let n = o.x_from(v, hi);
    o.set_xmm(r, n)
}

fn set_lo32<O: Ops>(o: &mut O, r: usize, v: O::V) {
    let x = o.xmm(r);
    let lo = o.x_lo(x);
    let keep = o.c(0xffff_ffff_0000_0000);
    let lo = o.bin(Bin::And, lo, keep);
    let m = o.c(0xffff_ffff);
    let v = o.bin(Bin::And, v, m);
    let lo = o.bin(Bin::Or, lo, v);
    let hi = o.x_hi(x);
    let n = o.x_from(lo, hi);
    o.set_xmm(r, n)
}

/// the four 32-bit lanes of a vector (zero-extended)
pub(crate) fn lanes32<O: Ops>(o: &mut O, x: O::X) -> [O::V; 4] {
    let lo = o.x_lo(x);
    let hi = o.x_hi(x);
    let m = o.c(0xffff_ffff);
    let s = o.c(32);
    let l0 = o.bin(Bin::And, lo, m);
    let l1 = o.bin(Bin::Shr, lo, s);
    let l2 = o.bin(Bin::And, hi, m);
    let l3 = o.bin(Bin::Shr, hi, s);
    [l0, l1, l2, l3]
}

/// the low 32 bits of a and b as one 64-bit value (a in the low half)
pub(crate) fn pair32<O: Ops>(o: &mut O, a: O::V, b: O::V) -> O::V {
    let m = o.c(0xffff_ffff);
    let s = o.c(32);
    let a = o.bin(Bin::And, a, m);
    let b = o.bin(Bin::Shl, b, s);
    o.bin(Bin::Or, a, b)
}

fn pack32<O: Ops>(o: &mut O, l: [O::V; 4]) -> O::X {
    let lo = pair32(o, l[0], l[1]);
    let hi = pair32(o, l[2], l[3]);
    o.x_from(lo, hi)
}

/// maskmovdqu / maskmovq: store the bytes of each (data, mask) half whose mask byte has the top bit set, at DS:rDI
pub(crate) fn masked_store<O: Ops>(o: &mut O, i: &Instruction, halves: &[(O::V, O::V)]) {
    let di = o.gpr(7);
    let base = if i.op_kind(0) == OpKind::MemorySegEDI {
        let m = o.c(0xffff_ffff);
        o.bin(Bin::And, di, m)
    } else {
        di
    };
    for (h, &(v, m)) in halves.iter().enumerate() {
        for k in 0..8u64 {
            let sh = o.c(8 * k + 7);
            let bit = o.bin(Bin::Shr, m, sh);
            let one = o.c(1);
            let bit = o.bin(Bin::And, bit, one);
            let z = o.c(0);
            let c = o.cmp(Cmp::Ne, bit, z);
            let off = o.c(8 * h as u64 + k);
            let a = o.bin(Bin::Add, base, off);
            let s8 = o.c(8 * k);
            let byte = o.bin(Bin::Shr, v, s8);
            o.if_then(c, &mut |o| o.store(a, 1, byte));
        }
    }
}

/// unary packed operation on the source (sqrtps, rcpps, ...)
fn unv<O: Ops>(o: &mut O, i: &Instruction, op: VOp) -> Flow<O::V, O::B> {
    let d = xreg(i.op_register(0));
    let b = src128(o, i, 1);
    let r = o.vop(op, b, b);
    o.set_xmm(d, r);
    Flow::Next
}

fn binv<O: Ops>(o: &mut O, i: &Instruction, op: VOp) -> Flow<O::V, O::B> {
    let d = xreg(i.op_register(0));
    let a = o.xmm(d);
    let b = src128(o, i, 1);
    let r = o.vop(op, a, b);
    o.set_xmm(d, r);
    Flow::Next
}

fn scalar_f64<O: Ops>(o: &mut O, i: &Instruction, op: FOp) -> Flow<O::V, O::B> {
    let d = xreg(i.op_register(0));
    let x = o.xmm(d);
    let a = o.x_lo(x);
    let b = src64(o, i, 1);
    let r = o.fop(op, a, b);
    set_lo64(o, d, r);
    Flow::Next
}

fn scalar_f32<O: Ops>(o: &mut O, i: &Instruction, op: FOp) -> Flow<O::V, O::B> {
    let d = xreg(i.op_register(0));
    let x = o.xmm(d);
    let a = o.x_lo(x);
    let m = o.c(0xffff_ffff);
    let a = o.bin(Bin::And, a, m);
    let b = src32(o, i, 1);
    let r = o.fop(op, a, b);
    set_lo32(o, d, r);
    Flow::Next
}

fn shift_imm_or_reg<O: Ops>(
    o: &mut O,
    i: &Instruction,
    imm_op: VImm,
    bits: u32,
) -> Flow<O::V, O::B> {
    let d = xreg(i.op_register(0));
    let a = o.xmm(d);
    if i.op_kind(1) == OpKind::Immediate8 {
        let r = o.vimm(imm_op, a, i.immediate(1) as u8);
        o.set_xmm(d, r);
        return Flow::Next;
    }
    // shift count from xmm/m128 (low 64 bits); counts >= element width shift everything out (or fill with sign)
    let cnt = src64(o, i, 1);
    let lim = o.c(bits as u64);
    let big = o.cmp(Cmp::Ule, lim, cnt);
    let small = o.not_b(big);
    let mut out = a;
    // general path: loop over the possible counts is too costly; instead split by lane using the scalar ops
    let lanes = 128 / bits;
    let mut lo = o.c(0);
    let mut hi = o.c(0);
    let alo = o.x_lo(a);
    let ahi = o.x_hi(a);
    for lane in 0..lanes {
        let (src, sh) = if lane * bits < 64 {
            (alo, lane * bits)
        } else {
            (ahi, lane * bits - 64)
        };
        let s = o.c(sh as u64);
        let e = o.bin(Bin::Shr, src, s);
        let em = o.c(crate::flags::mask(bits / 8));
        let e = o.bin(Bin::And, e, em);
        let r = match imm_op {
            VImm::Shl16 | VImm::Shl32 | VImm::Shl64 => {
                let v = o.bin(Bin::Shl, e, cnt);
                let z = o.c(0);
                o.select(small, v, z)
            }
            VImm::Shr16 | VImm::Shr32 | VImm::Shr64 => {
                let v = o.bin(Bin::Shr, e, cnt);
                let z = o.c(0);
                o.select(small, v, z)
            }
            _ => {
                let se = o.sext(e, bits);
                let m1 = o.c(bits as u64 - 1);
                let c = o.select(small, cnt, m1);
                o.bin(Bin::Sar, se, c)
            }
        };
        let r = o.bin(Bin::And, r, em);
        let r = o.bin(Bin::Shl, r, s);
        if lane * bits < 64 {
            lo = o.bin(Bin::Or, lo, r)
        } else {
            hi = o.bin(Bin::Or, hi, r)
        }
    }
    out = {
        let _ = out;
        o.x_from(lo, hi)
    };
    o.set_xmm(d, out);
    Flow::Next
}

pub fn exec_sse<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    // forms with MMX registers (they share mnemonics with the XMM forms)
    if crate::sem_mmx::is_mmx(i) {
        return crate::sem_mmx::exec_mmx(o, i);
    }
    match i.mnemonic() {
        M::Movups | M::Movaps | M::Movdqu | M::Movdqa | M::Movapd | M::Movupd => {
            let v = src128(o, i, 1);
            dst128(o, i, v);
            Flow::Next
        }
        M::Movsd | M::Movss if i.op_count() == 2 => {
            let sz = if i.mnemonic() == M::Movsd { 8 } else { 4 };
            match (i.op_kind(0), i.op_kind(1)) {
                (OpKind::Register, OpKind::Register) => {
                    let s = {
                        let x = o.xmm(xreg(i.op_register(1)));
                        o.x_lo(x)
                    };
                    if sz == 8 {
                        set_lo64(o, xreg(i.op_register(0)), s)
                    } else {
                        set_lo32(o, xreg(i.op_register(0)), s)
                    }
                }
                (OpKind::Register, _) => {
                    // load zero-extends to 128 bits
                    let a = ea(o, i);
                    let v = o.load(a, sz);
                    let z = o.c(0);
                    let x = o.x_from(v, z);
                    o.set_xmm(xreg(i.op_register(0)), x);
                }
                _ => {
                    let x = o.xmm(xreg(i.op_register(1)));
                    let v = o.x_lo(x);
                    let a = ea(o, i);
                    o.store(a, sz, v);
                }
            }
            Flow::Next
        }
        M::Movd | M::Movq => {
            let sz = if i.mnemonic() == M::Movd { 4 } else { 8 };
            let to_x = i.op_kind(0) == OpKind::Register && i.op_register(0).is_xmm();
            if to_x {
                let v = if i.op_kind(1) == OpKind::Register && i.op_register(1).is_xmm() {
                    let x = o.xmm(xreg(i.op_register(1)));
                    o.x_lo(x)
                } else {
                    let l = loc(o, i, 1);
                    match l {
                        Loc::Reg(r, s, h) => get_reg(o, r, s, h),
                        Loc::Mem(a, _) => o.load(a, sz),
                        Loc::Imm(v, _) => o.c(v),
                    }
                };
                let v = if sz == 4 {
                    let m = o.c(0xffff_ffff);
                    o.bin(Bin::And, v, m)
                } else {
                    v
                };
                let z = o.c(0);
                let x = o.x_from(v, z);
                o.set_xmm(xreg(i.op_register(0)), x);
            } else {
                let x = o.xmm(xreg(i.op_register(1)));
                let v = o.x_lo(x);
                match i.op_kind(0) {
                    OpKind::Register => {
                        let (r, _, _) = crate::sem::gpr_info(i.op_register(0));
                        put_reg(o, r, sz, false, v)
                    }
                    _ => {
                        let a = ea(o, i);
                        o.store(a, sz, v)
                    }
                }
            }
            Flow::Next
        }
        M::Movhps | M::Movhpd | M::Movlps | M::Movlpd => {
            let high = matches!(i.mnemonic(), M::Movhps | M::Movhpd);
            if i.op_kind(0) == OpKind::Register {
                let d = xreg(i.op_register(0));
                let a = ea(o, i);
                let v = o.load(a, 8);
                let x = o.xmm(d);
                let n = if high {
                    let lo = o.x_lo(x);
                    o.x_from(lo, v)
                } else {
                    let hi = o.x_hi(x);
                    o.x_from(v, hi)
                };
                o.set_xmm(d, n);
            } else {
                let x = o.xmm(xreg(i.op_register(1)));
                let v = if high { o.x_hi(x) } else { o.x_lo(x) };
                let a = ea(o, i);
                o.store(a, 8, v);
            }
            Flow::Next
        }
        M::Movhlps | M::Movlhps => {
            let d = xreg(i.op_register(0));
            let s = o.xmm(xreg(i.op_register(1)));
            let x = o.xmm(d);
            let n = if i.mnemonic() == M::Movhlps {
                let v = o.x_hi(s);
                let hi = o.x_hi(x);
                o.x_from(v, hi)
            } else {
                let v = o.x_lo(s);
                let lo = o.x_lo(x);
                o.x_from(lo, v)
            };
            o.set_xmm(d, n);
            Flow::Next
        }
        M::Pxor | M::Xorps | M::Xorpd => binv(o, i, VOp::Xor),
        M::Pand | M::Andps | M::Andpd => binv(o, i, VOp::And),
        M::Por | M::Orps | M::Orpd => binv(o, i, VOp::Or),
        M::Pandn | M::Andnps | M::Andnpd => binv(o, i, VOp::AndNot),
        M::Paddb => binv(o, i, VOp::Add8),
        M::Paddw => binv(o, i, VOp::Add16),
        M::Paddd => binv(o, i, VOp::Add32),
        M::Paddq => binv(o, i, VOp::Add64),
        M::Psubb => binv(o, i, VOp::Sub8),
        M::Psubw => binv(o, i, VOp::Sub16),
        M::Psubd => binv(o, i, VOp::Sub32),
        M::Psubq => binv(o, i, VOp::Sub64),
        M::Psubusb => binv(o, i, VOp::SubSatU8),
        M::Psubusw => binv(o, i, VOp::SubSatU16),
        M::Paddusb => binv(o, i, VOp::AddSatU8),
        M::Paddusw => binv(o, i, VOp::AddSatU16),
        M::Pminub => binv(o, i, VOp::MinU8),
        M::Pmaxub => binv(o, i, VOp::MaxU8),
        M::Pmullw => binv(o, i, VOp::MulLo16),
        M::Pmuludq => binv(o, i, VOp::MulU32x2),
        M::Pcmpeqb => binv(o, i, VOp::Eq8),
        M::Pcmpeqw => binv(o, i, VOp::Eq16),
        M::Pcmpeqd => binv(o, i, VOp::Eq32),
        M::Pcmpgtb => binv(o, i, VOp::Gt8S),
        M::Pcmpgtw => binv(o, i, VOp::Gt16S),
        M::Pcmpgtd => binv(o, i, VOp::Gt32S),
        M::Punpcklbw => binv(o, i, VOp::UnpackLo8),
        M::Punpcklwd => binv(o, i, VOp::UnpackLo16),
        M::Punpckldq | M::Unpcklps => binv(o, i, VOp::UnpackLo32),
        M::Punpcklqdq | M::Unpcklpd => binv(o, i, VOp::UnpackLo64),
        M::Punpckhbw => binv(o, i, VOp::UnpackHi8),
        M::Punpckhwd => binv(o, i, VOp::UnpackHi16),
        M::Punpckhdq | M::Unpckhps => binv(o, i, VOp::UnpackHi32),
        M::Punpckhqdq | M::Unpckhpd => binv(o, i, VOp::UnpackHi64),
        M::Packsswb => binv(o, i, VOp::PackSs16To8),
        M::Packuswb => binv(o, i, VOp::PackUs16To8),
        M::Packssdw => binv(o, i, VOp::PackSs32To16),
        M::Addpd => binv(o, i, VOp::AddF64),
        M::Subpd => binv(o, i, VOp::SubF64),
        M::Mulpd => binv(o, i, VOp::MulF64),
        M::Divpd => binv(o, i, VOp::DivF64),
        M::Addps => binv(o, i, VOp::AddF32),
        M::Subps => binv(o, i, VOp::SubF32),
        M::Mulps => binv(o, i, VOp::MulF32),
        M::Divps => binv(o, i, VOp::DivF32),
        M::Psllw => shift_imm_or_reg(o, i, VImm::Shl16, 16),
        M::Pslld => shift_imm_or_reg(o, i, VImm::Shl32, 32),
        M::Psllq => shift_imm_or_reg(o, i, VImm::Shl64, 64),
        M::Psrlw => shift_imm_or_reg(o, i, VImm::Shr16, 16),
        M::Psrld => shift_imm_or_reg(o, i, VImm::Shr32, 32),
        M::Psrlq => shift_imm_or_reg(o, i, VImm::Shr64, 64),
        M::Psraw => shift_imm_or_reg(o, i, VImm::Sar16, 16),
        M::Psrad => shift_imm_or_reg(o, i, VImm::Sar32, 32),
        M::Pslldq | M::Psrldq => {
            let d = xreg(i.op_register(0));
            let a = o.xmm(d);
            let r = o.vimm(
                if i.mnemonic() == M::Pslldq {
                    VImm::ShlBytes
                } else {
                    VImm::ShrBytes
                },
                a,
                i.immediate(1) as u8,
            );
            o.set_xmm(d, r);
            Flow::Next
        }
        M::Pshufd | M::Pshuflw | M::Pshufhw => {
            let s = src128(o, i, 1);
            let op = match i.mnemonic() {
                M::Pshufd => VImm::Shuf32,
                M::Pshuflw => VImm::ShufLo16,
                _ => VImm::ShufHi16,
            };
            let r = o.vimm(op, s, i.immediate(2) as u8);
            o.set_xmm(xreg(i.op_register(0)), r);
            Flow::Next
        }
        M::Shufps | M::Shufpd => {
            let d = xreg(i.op_register(0));
            let a = o.xmm(d);
            let b = src128(o, i, 1);
            let r = o.vshuf(
                a,
                b,
                i.immediate(2) as u8,
                if i.mnemonic() == M::Shufps { 4 } else { 8 },
            );
            o.set_xmm(d, r);
            Flow::Next
        }
        M::Pmovmskb | M::Movmskpd | M::Movmskps => {
            let x = o.xmm(xreg(i.op_register(1)));
            let v = match i.mnemonic() {
                M::Pmovmskb => o.vmask8(x),
                M::Movmskpd => {
                    let lo = o.x_lo(x);
                    let hi = o.x_hi(x);
                    let s = o.c(63);
                    let a = o.bin(Bin::Shr, lo, s);
                    let b = o.bin(Bin::Shr, hi, s);
                    let one = o.c(1);
                    let b = o.bin(Bin::Shl, b, one);
                    o.bin(Bin::Or, a, b)
                }
                _ => {
                    let lo = o.x_lo(x);
                    let hi = o.x_hi(x);
                    let mut acc = o.c(0);
                    for (k, (w, sh)) in [(lo, 31u64), (lo, 63), (hi, 31), (hi, 63)]
                        .into_iter()
                        .enumerate()
                    {
                        let s = o.c(sh);
                        let bit = o.bin(Bin::Shr, w, s);
                        let one = o.c(1);
                        let bit = o.bin(Bin::And, bit, one);
                        let kk = o.c(k as u64);
                        let bit = o.bin(Bin::Shl, bit, kk);
                        acc = o.bin(Bin::Or, acc, bit);
                    }
                    acc
                }
            };
            let (r, _, _) = crate::sem::gpr_info(i.op_register(0));
            put_reg(o, r, 8, false, v);
            Flow::Next
        }
        M::Pextrw => {
            let x = o.xmm(xreg(i.op_register(1)));
            let n = (i.immediate(2) & 7) as u64;
            let w = if n < 4 { o.x_lo(x) } else { o.x_hi(x) };
            let s = o.c((n % 4) * 16);
            let v = o.bin(Bin::Shr, w, s);
            let m = o.c(0xffff);
            let v = o.bin(Bin::And, v, m);
            match i.op_kind(0) {
                OpKind::Register => {
                    let (r, _, _) = crate::sem::gpr_info(i.op_register(0));
                    put_reg(o, r, 8, false, v)
                }
                // the SSE4.1 form (66 0F 3A 15) stores to memory
                _ => {
                    let a = ea(o, i);
                    o.store(a, 2, v)
                }
            }
            Flow::Next
        }
        M::Pinsrw => {
            let d = xreg(i.op_register(0));
            let v = {
                let l = loc(o, i, 1);
                match l {
                    Loc::Reg(r, _, _) => get_reg(o, r, 2, false),
                    Loc::Mem(a, _) => o.load(a, 2),
                    Loc::Imm(v, _) => o.c(v),
                }
            };
            let n = (i.immediate(2) & 7) as u64;
            let x = o.xmm(d);
            let (w, hi_part) = if n < 4 {
                (o.x_lo(x), false)
            } else {
                (o.x_hi(x), true)
            };
            let sh = (n % 4) * 16;
            let keep = o.c(!(0xffffu64 << sh));
            let w = o.bin(Bin::And, w, keep);
            let m = o.c(0xffff);
            let v = o.bin(Bin::And, v, m);
            let s = o.c(sh);
            let v = o.bin(Bin::Shl, v, s);
            let w = o.bin(Bin::Or, w, v);
            let n2 = if hi_part {
                let lo = o.x_lo(x);
                o.x_from(lo, w)
            } else {
                let hi = o.x_hi(x);
                o.x_from(w, hi)
            };
            o.set_xmm(d, n2);
            Flow::Next
        }
        M::Minps => binv(o, i, VOp::MinF32),
        M::Maxps => binv(o, i, VOp::MaxF32),
        M::Minpd => binv(o, i, VOp::MinF64),
        M::Maxpd => binv(o, i, VOp::MaxF64),
        M::Sqrtps => unv(o, i, VOp::SqrtF32),
        M::Sqrtpd => unv(o, i, VOp::SqrtF64),
        M::Rcpps => unv(o, i, VOp::RcpF32),
        M::Rsqrtps => unv(o, i, VOp::RsqrtF32),
        M::Rcpss | M::Rsqrtss => {
            let d = xreg(i.op_register(0));
            let b = src32(o, i, 1);
            let z = o.c(0);
            let x = o.x_from(b, z);
            let r = o.vop(
                if i.mnemonic() == M::Rcpss {
                    VOp::RcpF32
                } else {
                    VOp::RsqrtF32
                },
                x,
                x,
            );
            let v = o.x_lo(r);
            set_lo32(o, d, v);
            Flow::Next
        }
        M::Cmpps | M::Cmppd => {
            let p = (i.immediate(2) & 7) as u8;
            binv(
                o,
                i,
                if i.mnemonic() == M::Cmpps {
                    VOp::CmpF32(p)
                } else {
                    VOp::CmpF64(p)
                },
            )
        }
        M::Pavgb => binv(o, i, VOp::AvgU8),
        M::Pavgw => binv(o, i, VOp::AvgU16),
        M::Paddsb => binv(o, i, VOp::AddSatS8),
        M::Paddsw => binv(o, i, VOp::AddSatS16),
        M::Psubsb => binv(o, i, VOp::SubSatS8),
        M::Psubsw => binv(o, i, VOp::SubSatS16),
        M::Pminsw => binv(o, i, VOp::MinS16),
        M::Pmaxsw => binv(o, i, VOp::MaxS16),
        M::Pmulhw => binv(o, i, VOp::MulHiS16),
        M::Pmulhuw => binv(o, i, VOp::MulHiU16),
        M::Pmaddwd => binv(o, i, VOp::MAddWd),
        M::Psadbw => binv(o, i, VOp::SadBw),
        M::Cvtdq2ps | M::Cvtps2dq | M::Cvttps2dq => {
            let s = src128(o, i, 1);
            let l = lanes32(o, s);
            let z = o.c(0);
            let mut r = [z; 4];
            for k in 0..4 {
                r[k] = match i.mnemonic() {
                    M::Cvtdq2ps => o.fop(FOp::I32ToF32, l[k], z),
                    M::Cvttps2dq => o.fop(FOp::F32ToI32Trunc, l[k], z),
                    _ => {
                        let d = o.fop(FOp::F32ToF64, l[k], z);
                        o.fop(FOp::F64ToI32Round, d, z)
                    }
                };
            }
            let x = pack32(o, r);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        M::Cvtps2pd => {
            let a = src64(o, i, 1);
            let m = o.c(0xffff_ffff);
            let s32 = o.c(32);
            let z = o.c(0);
            let l0 = o.bin(Bin::And, a, m);
            let l1 = o.bin(Bin::Shr, a, s32);
            let d0 = o.fop(FOp::F32ToF64, l0, z);
            let d1 = o.fop(FOp::F32ToF64, l1, z);
            let x = o.x_from(d0, d1);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        M::Cvtpd2ps | M::Cvtpd2dq => {
            let s = src128(o, i, 1);
            let z = o.c(0);
            let lo = o.x_lo(s);
            let hi = o.x_hi(s);
            let op = if i.mnemonic() == M::Cvtpd2ps {
                FOp::F64ToF32
            } else {
                FOp::F64ToI32Round
            };
            let a = o.fop(op, lo, z);
            let b = o.fop(op, hi, z);
            let v = pair32(o, a, b);
            let x = o.x_from(v, z);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        // non-temporal stores: ordinary stores here
        M::Movntdq | M::Movntps | M::Movntpd => {
            let v = o.xmm(xreg(i.op_register(1)));
            dst128(o, i, v);
            Flow::Next
        }
        M::Movnti => {
            let s = op_size(i, 0);
            let (r, _, _) = crate::sem::gpr_info(i.op_register(1));
            let v = get_reg(o, r, s, false);
            let a = ea(o, i);
            o.store(a, s, v);
            Flow::Next
        }
        M::Maskmovdqu => {
            let x = o.xmm(xreg(i.op_register(1)));
            let m = o.xmm(xreg(i.op_register(2)));
            let (xl, ml, xh, mh) = (o.x_lo(x), o.x_lo(m), o.x_hi(x), o.x_hi(m));
            masked_store(o, i, &[(xl, ml), (xh, mh)]);
            Flow::Next
        }
        M::Addsd => scalar_f64(o, i, FOp::AddF64),
        M::Subsd => scalar_f64(o, i, FOp::SubF64),
        M::Mulsd => scalar_f64(o, i, FOp::MulF64),
        M::Divsd => scalar_f64(o, i, FOp::DivF64),
        M::Minsd => scalar_f64(o, i, FOp::MinF64),
        M::Maxsd => scalar_f64(o, i, FOp::MaxF64),
        M::Sqrtsd => scalar_f64(o, i, FOp::SqrtF64),
        M::Addss => scalar_f32(o, i, FOp::AddF32),
        M::Subss => scalar_f32(o, i, FOp::SubF32),
        M::Mulss => scalar_f32(o, i, FOp::MulF32),
        M::Divss => scalar_f32(o, i, FOp::DivF32),
        M::Minss => scalar_f32(o, i, FOp::MinF32),
        M::Maxss => scalar_f32(o, i, FOp::MaxF32),
        M::Sqrtss => scalar_f32(o, i, FOp::SqrtF32),
        M::Cmpsd | M::Cmpss if i.op_count() == 3 => {
            let d = xreg(i.op_register(0));
            let x = o.xmm(d);
            let a = o.x_lo(x);
            let f64p = i.mnemonic() == M::Cmpsd;
            let b = if f64p { src64(o, i, 1) } else { src32(o, i, 1) };
            let pred = o.c(i.immediate(2) & 7);
            // the predicate selects the comparison; the helper op takes (a, b) and the predicate packed in the high bits of b is avoided:
            // encode as fop on (a, pred<<?)... keep it simple: compute via CmpPred with b and pred passed through helper_out
            let r = o.fop(
                if f64p {
                    FOp::CmpPredF64
                } else {
                    FOp::CmpPredF32
                },
                a,
                b,
            );
            let _ = pred;
            let _ = r;
            // CmpPred* return a 3-bit code: bit0 = less, bit1 = equal, bit2 = unordered
            let code = r;
            let p = (i.immediate(2) & 7) as u64;
            let one = o.c(1);
            let two = o.c(2);
            let four = o.c(4);
            let lt = o.bin(Bin::And, code, one);
            let eq = o.bin(Bin::And, code, two);
            let un = o.bin(Bin::And, code, four);
            let z = o.c(0);
            let t = match p {
                0 => o.cmp(Cmp::Ne, eq, z),
                1 => o.cmp(Cmp::Ne, lt, z),
                2 => {
                    let le = o.bin(Bin::Or, lt, eq);
                    o.cmp(Cmp::Ne, le, z)
                }
                3 => o.cmp(Cmp::Ne, un, z),
                4 => o.cmp(Cmp::Eq, eq, z),
                5 => o.cmp(Cmp::Eq, lt, z),
                6 => {
                    let le = o.bin(Bin::Or, lt, eq);
                    o.cmp(Cmp::Eq, le, z)
                }
                _ => o.cmp(Cmp::Eq, un, z),
            };
            let ones = o.c(if f64p { u64::MAX } else { 0xffff_ffff });
            let v = o.select(t, ones, z);
            if f64p {
                set_lo64(o, d, v)
            } else {
                set_lo32(o, d, v)
            }
            Flow::Next
        }
        M::Comisd | M::Ucomisd | M::Comiss | M::Ucomiss => {
            let f64p = matches!(i.mnemonic(), M::Comisd | M::Ucomisd);
            let x = o.xmm(xreg(i.op_register(0)));
            let a = o.x_lo(x);
            let a = if f64p {
                a
            } else {
                let m = o.c(0xffff_ffff);
                o.bin(Bin::And, a, m)
            };
            let b = if f64p { src64(o, i, 1) } else { src32(o, i, 1) };
            let f = o.fop(
                if f64p {
                    FOp::CmpFlagsF64
                } else {
                    FOp::CmpFlagsF32
                },
                a,
                b,
            );
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Cvtsi2sd | M::Cvtsi2ss => {
            let s = op_size(i, 1);
            let v = {
                let l = loc(o, i, 1);
                match l {
                    Loc::Reg(r, sz, h) => get_reg(o, r, sz, h),
                    Loc::Mem(a, sz) => o.load(a, sz),
                    Loc::Imm(v, _) => o.c(v),
                }
            };
            let f64p = i.mnemonic() == M::Cvtsi2sd;
            let op = match (f64p, s) {
                (true, 8) => FOp::I64ToF64,
                (true, _) => FOp::I32ToF64,
                (false, 8) => FOp::I64ToF32,
                _ => FOp::I32ToF32,
            };
            let z = o.c(0);
            let r = o.fop(op, v, z);
            let d = xreg(i.op_register(0));
            if f64p {
                set_lo64(o, d, r)
            } else {
                set_lo32(o, d, r)
            }
            Flow::Next
        }
        M::Cvttsd2si | M::Cvtsd2si | M::Cvttss2si | M::Cvtss2si => {
            let s = op_size(i, 0);
            let f64p = matches!(i.mnemonic(), M::Cvttsd2si | M::Cvtsd2si);
            let trunc = matches!(i.mnemonic(), M::Cvttsd2si | M::Cvttss2si);
            let a = if f64p { src64(o, i, 1) } else { src32(o, i, 1) };
            let op = match (f64p, trunc, s) {
                (true, true, 8) => FOp::F64ToI64Trunc,
                (true, true, _) => FOp::F64ToI32Trunc,
                (false, true, 8) => FOp::F32ToI64Trunc,
                (false, true, _) => FOp::F32ToI32Trunc,
                (true, false, 8) => FOp::F64ToI64Round,
                (true, false, _) => FOp::F64ToI32Round,
                (false, false, 8) => {
                    let z = o.c(0);
                    let d = o.fop(FOp::F32ToF64, a, z);
                    let r = o.fop(FOp::F64ToI64Round, d, z);
                    let (r0, _, _) = crate::sem::gpr_info(i.op_register(0));
                    put_reg(o, r0, s, false, r);
                    return Flow::Next;
                }
                (false, false, _) => {
                    let z = o.c(0);
                    let d = o.fop(FOp::F32ToF64, a, z);
                    let r = o.fop(FOp::F64ToI32Round, d, z);
                    let (r0, _, _) = crate::sem::gpr_info(i.op_register(0));
                    put_reg(o, r0, s, false, r);
                    return Flow::Next;
                }
            };
            let z = o.c(0);
            let r = o.fop(op, a, z);
            let (r0, _, _) = crate::sem::gpr_info(i.op_register(0));
            put_reg(o, r0, s, false, r);
            Flow::Next
        }
        M::Cvtss2sd => {
            let a = src32(o, i, 1);
            let z = o.c(0);
            let r = o.fop(FOp::F32ToF64, a, z);
            set_lo64(o, xreg(i.op_register(0)), r);
            Flow::Next
        }
        M::Cvtsd2ss => {
            let a = src64(o, i, 1);
            let z = o.c(0);
            let r = o.fop(FOp::F64ToF32, a, z);
            set_lo32(o, xreg(i.op_register(0)), r);
            Flow::Next
        }
        M::Cvtdq2pd => {
            let a = src64(o, i, 1);
            let z = o.c(0);
            let lo32 = o.sext(a, 32);
            let s32 = o.c(32);
            let hi32 = o.bin(Bin::Sar, a, s32);
            let l = o.fop(FOp::I32ToF64, lo32, z);
            let h = o.fop(FOp::I32ToF64, hi32, z);
            let x = o.x_from(l, h);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        M::Cvttpd2dq => {
            let s = src128(o, i, 1);
            let z = o.c(0);
            let lo = o.x_lo(s);
            let hi = o.x_hi(s);
            let a = o.fop(FOp::F64ToI32Trunc, lo, z);
            let b = o.fop(FOp::F64ToI32Trunc, hi, z);
            let m = o.c(0xffff_ffff);
            let a = o.bin(Bin::And, a, m);
            let b = o.bin(Bin::And, b, m);
            let s32 = o.c(32);
            let b = o.bin(Bin::Shl, b, s32);
            let v = o.bin(Bin::Or, a, b);
            let x = o.x_from(v, z);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        // SSE3
        M::Addsubps => binv(o, i, VOp::AddSubF32),
        M::Addsubpd => binv(o, i, VOp::AddSubF64),
        M::Haddps => binv(o, i, VOp::HAddF32),
        M::Haddpd => binv(o, i, VOp::HAddF64),
        M::Hsubps => binv(o, i, VOp::HSubF32),
        M::Hsubpd => binv(o, i, VOp::HSubF64),
        M::Movddup => {
            let v = src64(o, i, 1);
            let x = o.x_from(v, v);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        M::Movsldup | M::Movshdup => {
            let v = src128(o, i, 1);
            let pick = if i.mnemonic() == M::Movsldup {
                0xa0
            } else {
                0xf5
            };
            let x = o.vimm(VImm::Shuf32, v, pick);
            o.set_xmm(xreg(i.op_register(0)), x);
            Flow::Next
        }
        M::Lddqu | M::Movntdqa => {
            let v = src128(o, i, 1);
            o.set_xmm(xreg(i.op_register(0)), v);
            Flow::Next
        }
        // SSSE3
        M::Pshufb => binv(o, i, VOp::Shufb),
        M::Phaddw => binv(o, i, VOp::HAdd16),
        M::Phaddd => binv(o, i, VOp::HAdd32),
        M::Phaddsw => binv(o, i, VOp::HAddSat16),
        M::Phsubw => binv(o, i, VOp::HSub16),
        M::Phsubd => binv(o, i, VOp::HSub32),
        M::Phsubsw => binv(o, i, VOp::HSubSat16),
        M::Pmaddubsw => binv(o, i, VOp::MAddUbSw),
        M::Pmulhrsw => binv(o, i, VOp::MulHrsW),
        M::Psignb => binv(o, i, VOp::Sign8),
        M::Psignw => binv(o, i, VOp::Sign16),
        M::Psignd => binv(o, i, VOp::Sign32),
        M::Pabsb => binv(o, i, VOp::Abs8),
        M::Pabsw => binv(o, i, VOp::Abs16),
        M::Pabsd => binv(o, i, VOp::Abs32),
        M::Palignr => binv(o, i, VOp::Align(i.immediate(2) as u8)),
        // SSE4.1
        M::Pmulld => binv(o, i, VOp::MulLo32),
        M::Pmuldq => binv(o, i, VOp::MulS32x2),
        M::Pminsb => binv(o, i, VOp::MinS8),
        M::Pmaxsb => binv(o, i, VOp::MaxS8),
        M::Pminuw => binv(o, i, VOp::MinU16),
        M::Pmaxuw => binv(o, i, VOp::MaxU16),
        M::Pminsd => binv(o, i, VOp::MinS32),
        M::Pmaxsd => binv(o, i, VOp::MaxS32),
        M::Pminud => binv(o, i, VOp::MinU32),
        M::Pmaxud => binv(o, i, VOp::MaxU32),
        M::Pcmpeqq => binv(o, i, VOp::Eq64),
        M::Packusdw => binv(o, i, VOp::PackUs32To16),
        M::Pblendw => binv(o, i, VOp::Blend16(i.immediate(2) as u8)),
        M::Blendps => binv(o, i, VOp::Blend32(i.immediate(2) as u8 & 15)),
        M::Blendpd => binv(o, i, VOp::Blend64(i.immediate(2) as u8 & 3)),
        M::Pblendvb | M::Blendvps | M::Blendvpd => {
            // the lanes whose top bit is set in XMM0 come from the source
            let m = o.xmm(0);
            let mask = match i.mnemonic() {
                M::Pblendvb => {
                    let z = o.vop(VOp::Xor, m, m);
                    o.vop(VOp::Gt8S, z, m)
                }
                M::Blendvps => o.vimm(VImm::Sar32, m, 31),
                _ => {
                    let hi = o.vimm(VImm::Shuf32, m, 0xf5);
                    o.vimm(VImm::Sar32, hi, 31)
                }
            };
            let d = xreg(i.op_register(0));
            let a = o.xmm(d);
            let b = src128(o, i, 1);
            let from_b = o.vop(VOp::And, mask, b);
            let from_a = o.vop(VOp::AndNot, mask, a);
            let r = o.vop(VOp::Or, from_a, from_b);
            o.set_xmm(d, r);
            Flow::Next
        }
        M::Ptest => {
            // ZF: a AND b is zero; CF: (NOT a) AND b is zero
            let a = o.xmm(xreg(i.op_register(0)));
            let b = src128(o, i, 1);
            let zero = |o: &mut O, x: O::X| {
                let lo = o.x_lo(x);
                let hi = o.x_hi(x);
                let v = o.bin(Bin::Or, lo, hi);
                let z = o.c(0);
                let c = o.cmp(Cmp::Eq, v, z);
                o.b2v(c)
            };
            let and = o.vop(VOp::And, a, b);
            let zf = zero(o, and);
            let andn = o.vop(VOp::AndNot, a, b);
            let cf = zero(o, andn);
            let six = o.c(6);
            let zf = o.bin(Bin::Shl, zf, six);
            let f = o.bin(Bin::Or, zf, cf);
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Pextrb | M::Pextrd | M::Pextrq | M::Extractps => {
            let w: u64 = match i.mnemonic() {
                M::Pextrb => 1,
                M::Pextrq => 8,
                _ => 4,
            };
            let x = o.xmm(xreg(i.op_register(1)));
            let n = i.immediate(2) & (16 / w - 1);
            let half = if n * w < 8 { o.x_lo(x) } else { o.x_hi(x) };
            let s = o.c((n * w % 8) * 8);
            let v = o.bin(Bin::Shr, half, s);
            let v = if w < 8 {
                let m = o.c(crate::flags::mask(w as u32));
                o.bin(Bin::And, v, m)
            } else {
                v
            };
            match i.op_kind(0) {
                OpKind::Register => {
                    let (r, _, _) = crate::sem::gpr_info(i.op_register(0));
                    put_reg(o, r, 8, false, v)
                }
                _ => {
                    let a = ea(o, i);
                    o.store(a, w as u32, v)
                }
            }
            Flow::Next
        }
        M::Pinsrb | M::Pinsrd | M::Pinsrq => {
            let w: u64 = match i.mnemonic() {
                M::Pinsrb => 1,
                M::Pinsrq => 8,
                _ => 4,
            };
            let d = xreg(i.op_register(0));
            let v = match loc(o, i, 1) {
                Loc::Reg(r, _, _) => get_reg(o, r, 8, false),
                Loc::Mem(a, _) => o.load(a, w as u32),
                Loc::Imm(v, _) => o.c(v),
            };
            let v = if w < 8 {
                let m = o.c(crate::flags::mask(w as u32));
                o.bin(Bin::And, v, m)
            } else {
                v
            };
            let n = i.immediate(2) & (16 / w - 1);
            let x = o.xmm(d);
            let (lo, hi) = (o.x_lo(x), o.x_hi(x));
            let high = n * w >= 8;
            let sh = (n * w % 8) * 8;
            let half = if high { hi } else { lo };
            let keep = o.c(!(crate::flags::mask(w as u32) << sh));
            let half = o.bin(Bin::And, half, keep);
            let s = o.c(sh);
            let v = o.bin(Bin::Shl, v, s);
            let half = o.bin(Bin::Or, half, v);
            let n2 = if high {
                o.x_from(lo, half)
            } else {
                o.x_from(half, hi)
            };
            o.set_xmm(d, n2);
            Flow::Next
        }
        M::Insertps => {
            let d = xreg(i.op_register(0));
            let a = o.xmm(d);
            let imm = i.immediate(2) as u8;
            // (from memory: the 32 bits there, whatever the source field says)
            let (b, imm) = match i.op_kind(1) {
                OpKind::Register => (o.xmm(xreg(i.op_register(1))), imm),
                _ => {
                    let at = ea(o, i);
                    let v = o.load(at, 4);
                    let z = o.c(0);
                    (o.x_from(v, z), imm & 0x3f)
                }
            };
            let r = o.vop(VOp::InsertPs(imm), a, b);
            o.set_xmm(d, r);
            Flow::Next
        }
        M::Pmovsxbw
        | M::Pmovsxbd
        | M::Pmovsxbq
        | M::Pmovsxwd
        | M::Pmovsxwq
        | M::Pmovsxdq
        | M::Pmovzxbw
        | M::Pmovzxbd
        | M::Pmovzxbq
        | M::Pmovzxwd
        | M::Pmovzxwq
        | M::Pmovzxdq => {
            let (from, to, signed) = match i.mnemonic() {
                M::Pmovsxbw => (1, 2, true),
                M::Pmovsxbd => (1, 4, true),
                M::Pmovsxbq => (1, 8, true),
                M::Pmovsxwd => (2, 4, true),
                M::Pmovsxwq => (2, 8, true),
                M::Pmovsxdq => (4, 8, true),
                M::Pmovzxbw => (1, 2, false),
                M::Pmovzxbd => (1, 4, false),
                M::Pmovzxbq => (1, 8, false),
                M::Pmovzxwd => (2, 4, false),
                M::Pmovzxwq => (2, 8, false),
                _ => (4, 8, false),
            };
            let b = src128(o, i, 1);
            let r = o.vop(VOp::Extend { from, to, signed }, b, b);
            o.set_xmm(xreg(i.op_register(0)), r);
            Flow::Next
        }
        M::Roundps | M::Roundpd => {
            let imm = i.immediate(2) as u8;
            let b = src128(o, i, 1);
            let op = if i.mnemonic() == M::Roundps {
                VOp::RoundF32(imm)
            } else {
                VOp::RoundF64(imm)
            };
            let r = o.vop(op, b, b);
            o.set_xmm(xreg(i.op_register(0)), r);
            Flow::Next
        }
        M::Roundss | M::Roundsd => {
            let imm = i.immediate(2) as u8;
            let b = src128(o, i, 1);
            let d = xreg(i.op_register(0));
            if i.mnemonic() == M::Roundss {
                let r = o.vop(VOp::RoundF32(imm), b, b);
                let v = o.x_lo(r);
                set_lo32(o, d, v)
            } else {
                let r = o.vop(VOp::RoundF64(imm), b, b);
                let v = o.x_lo(r);
                set_lo64(o, d, v)
            }
            Flow::Next
        }
        M::Dpps => binv(o, i, VOp::DotF32(i.immediate(2) as u8)),
        M::Dppd => binv(o, i, VOp::DotF64(i.immediate(2) as u8 & 0x33)),
        M::Mpsadbw => binv(o, i, VOp::MpSadBw(i.immediate(2) as u8 & 7)),
        M::Phminposuw => {
            let b = src128(o, i, 1);
            let r = o.vop(VOp::MinPosU16, b, b);
            o.set_xmm(xreg(i.op_register(0)), r);
            Flow::Next
        }
        // SSE4.2
        M::Pcmpgtq => binv(o, i, VOp::Gt64S),
        M::Crc32 => {
            let (r, size, _) = crate::sem::gpr_info(i.op_register(0));
            let crc = get_reg(o, r, 4, false);
            let n = op_size(i, 1);
            let data = match loc(o, i, 1) {
                Loc::Reg(g, s, h) => get_reg(o, g, s, h),
                Loc::Mem(a, _) => o.load(a, n),
                Loc::Imm(v, _) => o.c(v),
            };
            let v = o.fop(FOp::Crc32(n as u8), crc, data);
            put_reg(o, r, size.max(4), false, v);
            Flow::Next
        }
        M::Pcmpistri | M::Pcmpistrm => {
            let imm = i.immediate(2) as u8;
            let a = o.xmm(xreg(i.op_register(0)));
            let b = src128(o, i, 1);
            let ri = o.vop(VOp::PcmpIStrI(imm), a, b);
            if i.mnemonic() == M::Pcmpistri {
                let idx = o.x_lo(ri);
                put_reg(o, 1, 8, false, idx);
            } else {
                let m = o.vop(VOp::PcmpIStrM(imm), a, b);
                o.set_xmm(0, m);
            }
            let f = o.x_hi(ri);
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Pcmpestri | M::Pcmpestri64 | M::Pcmpestrm | M::Pcmpestrm64 => {
            let imm = i.immediate(2) as u8;
            let size = if matches!(i.mnemonic(), M::Pcmpestri64 | M::Pcmpestrm64) {
                8
            } else {
                4
            };
            let a = o.xmm(xreg(i.op_register(0)));
            let b = src128(o, i, 1);
            let args = [
                o.x_lo(a),
                o.x_hi(a),
                o.x_lo(b),
                o.x_hi(b),
                o.gpr(0),
                o.gpr(2),
                o.c(imm as u64),
                o.c(size),
            ];
            let idx = o.helper(Helper::PcmpEStr, &args);
            if matches!(i.mnemonic(), M::Pcmpestri | M::Pcmpestri64) {
                put_reg(o, 1, 8, false, idx);
            } else {
                let lo = o.helper_out(0);
                let hi = o.helper_out(1);
                let m = o.x_from(lo, hi);
                o.set_xmm(0, m);
            }
            let f = o.helper_out(2);
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Ldmxcsr | M::Stmxcsr | M::Fxsave | M::Fxsave64 | M::Fxrstor | M::Fxrstor64 => {
            crate::x87::exec_state(o, i)
        }
        m if is_x87(m) => crate::x87::exec_x87(o, i),
        _ => {
            let _ = Un::Not;
            Flow::Unsupported
        }
    }
}

fn is_x87(m: Mnemonic) -> bool {
    let n = format!("{:?}", m);
    n.starts_with('F') && n != "Femms"
}
