//! MMX semantics, and the SSE / SSE2 forms that read or write MMX registers, written against `Ops`.
//!
//! The MMX registers are the low 64 bits of the x87 physical registers (`Ops::mm`). Every MMX
//! instruction except EMMS sets TOP to 0 and all x87 tags to valid (`Ops::mmx_state`); the semantics make their
//! memory accesses first, so that a fault leaves the x87 state as it was.

use crate::ops::{Bin, Cmp, FOp, Flow, Ops, VImm, VOp};
use crate::sem::{ea, get_reg, gpr_info, put_reg};
use crate::sem_sse::{masked_store, pair32, src128, xreg};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

pub fn has_mm(i: &Instruction) -> bool {
    (0..i.op_count()).any(|k| i.op_kind(k) == OpKind::Register && i.op_register(k).is_mm())
}

/// handled here: the forms with an MMX register, and CVTPI2PS / CVTPI2PD from memory (no MMX state change then)
pub fn is_mmx(i: &Instruction) -> bool {
    has_mm(i)
        || matches!(
            i.mnemonic(),
            Mnemonic::Cvtpi2ps | Mnemonic::Cvtpi2pd | Mnemonic::Emms
        )
}

fn mmr(r: Register) -> usize {
    r.number()
}

/// source operand n: an MMX register, the low 64 bits of an XMM register, a general register, or `size` bytes of
/// memory (zero-extended)
fn src<O: Ops>(o: &mut O, i: &Instruction, n: u32, size: u32) -> O::V {
    match i.op_kind(n) {
        OpKind::Register => {
            let r = i.op_register(n);
            if r.is_mm() {
                o.mm(mmr(r))
            } else if r.is_xmm() {
                let x = o.xmm(xreg(r));
                o.x_lo(x)
            } else {
                let (g, s, h) = gpr_info(r);
                get_reg(o, g, s, h)
            }
        }
        _ => {
            let a = ea(o, i);
            o.load(a, size)
        }
    }
}

/// a lane-wise operation on 64-bit values through the 128-bit one (the high half is zero)
fn v64<O: Ops>(o: &mut O, op: VOp, a: O::V, b: O::V) -> O::V {
    let z = o.c(0);
    let xa = o.x_from(a, z);
    let xb = o.x_from(b, z);
    let r = o.vop(op, xa, xb);
    o.x_lo(r)
}

fn lanewise(m: Mnemonic) -> Option<VOp> {
    use Mnemonic as M;
    Some(match m {
        M::Paddb => VOp::Add8,
        M::Paddw => VOp::Add16,
        M::Paddd => VOp::Add32,
        M::Paddq => VOp::Add64,
        M::Psubb => VOp::Sub8,
        M::Psubw => VOp::Sub16,
        M::Psubd => VOp::Sub32,
        M::Psubq => VOp::Sub64,
        M::Paddsb => VOp::AddSatS8,
        M::Paddsw => VOp::AddSatS16,
        M::Paddusb => VOp::AddSatU8,
        M::Paddusw => VOp::AddSatU16,
        M::Psubsb => VOp::SubSatS8,
        M::Psubsw => VOp::SubSatS16,
        M::Psubusb => VOp::SubSatU8,
        M::Psubusw => VOp::SubSatU16,
        M::Pand => VOp::And,
        M::Pandn => VOp::AndNot,
        M::Por => VOp::Or,
        M::Pxor => VOp::Xor,
        M::Pcmpeqb => VOp::Eq8,
        M::Pcmpeqw => VOp::Eq16,
        M::Pcmpeqd => VOp::Eq32,
        M::Pcmpgtb => VOp::Gt8S,
        M::Pcmpgtw => VOp::Gt16S,
        M::Pcmpgtd => VOp::Gt32S,
        M::Pmullw => VOp::MulLo16,
        M::Pmulhw => VOp::MulHiS16,
        M::Pmulhuw => VOp::MulHiU16,
        M::Pmaddwd => VOp::MAddWd,
        M::Pmuludq => VOp::MulU32x2,
        M::Pavgb => VOp::AvgU8,
        M::Pavgw => VOp::AvgU16,
        M::Pminub => VOp::MinU8,
        M::Pmaxub => VOp::MaxU8,
        M::Pminsw => VOp::MinS16,
        M::Pmaxsw => VOp::MaxS16,
        M::Psadbw => VOp::SadBw,
        M::Pmaddubsw => VOp::MAddUbSw,
        M::Pmulhrsw => VOp::MulHrsW,
        M::Psignb => VOp::Sign8,
        M::Psignw => VOp::Sign16,
        M::Psignd => VOp::Sign32,
        M::Pabsb => VOp::Abs8,
        M::Pabsw => VOp::Abs16,
        M::Pabsd => VOp::Abs32,
        _ => return None,
    })
}

/// shifts of the lanes of a 64-bit value by a count from a register or memory (counts >= the lane width shift
/// everything out, or fill with the sign)
fn shift_lanes64<O: Ops>(o: &mut O, a: O::V, cnt: O::V, op: VImm, bits: u32) -> O::V {
    let lim = o.c(bits as u64);
    let big = o.cmp(Cmp::Ule, lim, cnt);
    let small = o.not_b(big);
    let mut acc = o.c(0);
    for lane in 0..(64 / bits) {
        let sh = o.c((lane * bits) as u64);
        let e = o.bin(Bin::Shr, a, sh);
        let em = o.c(crate::flags::mask(bits / 8));
        let e = o.bin(Bin::And, e, em);
        let r = match op {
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
        let r = o.bin(Bin::Shl, r, sh);
        acc = o.bin(Bin::Or, acc, r);
    }
    acc
}

pub fn exec_mmx<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let m = i.mnemonic();
    if let Some(op) = lanewise(m) {
        let d = mmr(i.op_register(0));
        let b = src(o, i, 1, 8);
        let a = o.mm(d);
        o.mmx_state(false);
        let r = v64(o, op, a, b);
        o.set_mm(d, r);
        return Flow::Next;
    }
    // SSSE3's forms whose lanes are not the 128-bit ones' low half
    let horizontal = match m {
        M::Phaddw => Some(VOp::HAdd16),
        M::Phaddd => Some(VOp::HAdd32),
        M::Phaddsw => Some(VOp::HAddSat16),
        M::Phsubw => Some(VOp::HSub16),
        M::Phsubd => Some(VOp::HSub32),
        M::Phsubsw => Some(VOp::HSubSat16),
        _ => None,
    };
    if horizontal.is_some() || matches!(m, M::Pshufb | M::Palignr) {
        let d = mmr(i.op_register(0));
        let b = src(o, i, 1, 8);
        let a = o.mm(d);
        o.mmx_state(false);
        let z = o.c(0);
        let r = match horizontal {
            // a's pairs, then b's: the low half of the 128-bit form on a:b
            Some(op) => {
                let x = o.x_from(a, b);
                let zx = o.x_from(z, z);
                let r = o.vop(op, x, zx);
                o.x_lo(r)
            }
            // b's bytes choose among a's eight (their low 3 bits), or zero
            None if m == M::Pshufb => {
                let keep = o.c(0x8787_8787_8787_8787);
                let b = o.bin(Bin::And, b, keep);
                v64(o, VOp::Shufb, a, b)
            }
            // the 16 bytes a:b shifted right: the 128-bit form on b:a and zero
            None => {
                let x = o.x_from(b, a);
                let zx = o.x_from(z, z);
                let r = o.vop(VOp::Align(i.immediate(2) as u8), zx, x);
                o.x_lo(r)
            }
        };
        o.set_mm(d, r);
        return Flow::Next;
    }
    match m {
        M::Emms => o.mmx_state(true),
        M::Movd | M::Movq => {
            let sz = if m == M::Movd { 4 } else { 8 };
            if i.op_kind(0) == OpKind::Register && i.op_register(0).is_mm() {
                let v = src(o, i, 1, sz);
                o.mmx_state(false);
                o.set_mm(mmr(i.op_register(0)), v);
            } else {
                let v = o.mm(mmr(i.op_register(1)));
                match i.op_kind(0) {
                    OpKind::Register => {
                        o.mmx_state(false);
                        let (r, _, _) = gpr_info(i.op_register(0));
                        put_reg(o, r, sz, false, v);
                    }
                    _ => {
                        let a = ea(o, i);
                        o.store(a, sz, v);
                        o.mmx_state(false);
                    }
                }
            }
        }
        M::Packsswb | M::Packssdw | M::Packuswb => {
            // the destination's lanes then the source's, saturated into one 64-bit value
            let d = mmr(i.op_register(0));
            let b = src(o, i, 1, 8);
            let a = o.mm(d);
            o.mmx_state(false);
            let x = o.x_from(a, b);
            let op = match m {
                M::Packsswb => VOp::PackSs16To8,
                M::Packssdw => VOp::PackSs32To16,
                _ => VOp::PackUs16To8,
            };
            let r = o.vop(op, x, x);
            let v = o.x_lo(r);
            o.set_mm(d, v);
        }
        M::Punpcklbw | M::Punpcklwd | M::Punpckldq => {
            // the memory form reads 32 bits
            let d = mmr(i.op_register(0));
            let b = src(o, i, 1, 4);
            let a = o.mm(d);
            o.mmx_state(false);
            let op = match m {
                M::Punpcklbw => VOp::UnpackLo8,
                M::Punpcklwd => VOp::UnpackLo16,
                _ => VOp::UnpackLo32,
            };
            let r = v64(o, op, a, b);
            o.set_mm(d, r);
        }
        M::Punpckhbw | M::Punpckhwd | M::Punpckhdq => {
            // the high halves interleaved: the low-half interleave of the halves shifted down
            let d = mmr(i.op_register(0));
            let b = src(o, i, 1, 8);
            let a = o.mm(d);
            o.mmx_state(false);
            let s32 = o.c(32);
            let ah = o.bin(Bin::Shr, a, s32);
            let bh = o.bin(Bin::Shr, b, s32);
            let op = match m {
                M::Punpckhbw => VOp::UnpackLo8,
                M::Punpckhwd => VOp::UnpackLo16,
                _ => VOp::UnpackLo32,
            };
            let r = v64(o, op, ah, bh);
            o.set_mm(d, r);
        }
        M::Psllw | M::Pslld | M::Psllq | M::Psrlw | M::Psrld | M::Psrlq | M::Psraw | M::Psrad => {
            let d = mmr(i.op_register(0));
            let (op, bits) = match m {
                M::Psllw => (VImm::Shl16, 16),
                M::Pslld => (VImm::Shl32, 32),
                M::Psllq => (VImm::Shl64, 64),
                M::Psrlw => (VImm::Shr16, 16),
                M::Psrld => (VImm::Shr32, 32),
                M::Psrlq => (VImm::Shr64, 64),
                M::Psraw => (VImm::Sar16, 16),
                _ => (VImm::Sar32, 32),
            };
            if i.op_kind(1) == OpKind::Immediate8 {
                let a = o.mm(d);
                o.mmx_state(false);
                let z = o.c(0);
                let x = o.x_from(a, z);
                let r = o.vimm(op, x, i.immediate(1) as u8);
                let v = o.x_lo(r);
                o.set_mm(d, v);
            } else {
                let cnt = src(o, i, 1, 8);
                let a = o.mm(d);
                o.mmx_state(false);
                let v = shift_lanes64(o, a, cnt, op, bits);
                o.set_mm(d, v);
            }
        }
        M::Pshufw => {
            let s = src(o, i, 1, 8);
            o.mmx_state(false);
            let z = o.c(0);
            let x = o.x_from(s, z);
            let r = o.vimm(VImm::ShufLo16, x, i.immediate(2) as u8);
            let v = o.x_lo(r);
            o.set_mm(mmr(i.op_register(0)), v);
        }
        M::Pmovmskb => {
            let a = o.mm(mmr(i.op_register(1)));
            o.mmx_state(false);
            let z = o.c(0);
            let x = o.x_from(a, z);
            let v = o.vmask8(x);
            let (r, _, _) = gpr_info(i.op_register(0));
            put_reg(o, r, 8, false, v);
        }
        M::Pextrw => {
            let a = o.mm(mmr(i.op_register(1)));
            o.mmx_state(false);
            let s = o.c((i.immediate(2) & 3) * 16);
            let v = o.bin(Bin::Shr, a, s);
            let k = o.c(0xffff);
            let v = o.bin(Bin::And, v, k);
            let (r, _, _) = gpr_info(i.op_register(0));
            put_reg(o, r, 8, false, v);
        }
        M::Pinsrw => {
            let d = mmr(i.op_register(0));
            let v = match i.op_kind(1) {
                OpKind::Register => {
                    let (g, _, _) = gpr_info(i.op_register(1));
                    get_reg(o, g, 2, false)
                }
                _ => {
                    let a = ea(o, i);
                    o.load(a, 2)
                }
            };
            let x = o.mm(d);
            o.mmx_state(false);
            let sh = (i.immediate(2) & 3) * 16;
            let keep = o.c(!(0xffffu64 << sh));
            let x = o.bin(Bin::And, x, keep);
            let k = o.c(0xffff);
            let v = o.bin(Bin::And, v, k);
            let s = o.c(sh);
            let v = o.bin(Bin::Shl, v, s);
            let r = o.bin(Bin::Or, x, v);
            o.set_mm(d, r);
        }
        M::Movntq => {
            let v = o.mm(mmr(i.op_register(1)));
            let a = ea(o, i);
            o.store(a, 8, v);
            o.mmx_state(false);
        }
        M::Maskmovq => {
            let v = o.mm(mmr(i.op_register(1)));
            let k = o.mm(mmr(i.op_register(2)));
            masked_store(o, i, &[(v, k)]);
            o.mmx_state(false);
        }
        M::Movq2dq => {
            let v = o.mm(mmr(i.op_register(1)));
            o.mmx_state(false);
            let z = o.c(0);
            let x = o.x_from(v, z);
            o.set_xmm(xreg(i.op_register(0)), x);
        }
        M::Movdq2q => {
            let x = o.xmm(xreg(i.op_register(1)));
            let v = o.x_lo(x);
            o.mmx_state(false);
            o.set_mm(mmr(i.op_register(0)), v);
        }
        M::Cvtpi2ps | M::Cvtpi2pd => {
            let s = src(o, i, 1, 8);
            if has_mm(i) {
                o.mmx_state(false);
            }
            let m32 = o.c(0xffff_ffff);
            let s32 = o.c(32);
            let z = o.c(0);
            let l0 = o.bin(Bin::And, s, m32);
            let l1 = o.bin(Bin::Shr, s, s32);
            let d = xreg(i.op_register(0));
            if m == M::Cvtpi2ps {
                // two floats into the low half; the high half is kept
                let f0 = o.fop(FOp::I32ToF32, l0, z);
                let f1 = o.fop(FOp::I32ToF32, l1, z);
                let lo = pair32(o, f0, f1);
                let x = o.xmm(d);
                let hi = o.x_hi(x);
                let n = o.x_from(lo, hi);
                o.set_xmm(d, n);
            } else {
                let f0 = o.fop(FOp::I32ToF64, l0, z);
                let f1 = o.fop(FOp::I32ToF64, l1, z);
                let n = o.x_from(f0, f1);
                o.set_xmm(d, n);
            }
        }
        M::Cvtps2pi | M::Cvttps2pi => {
            let s = src(o, i, 1, 8);
            o.mmx_state(false);
            let m32 = o.c(0xffff_ffff);
            let s32 = o.c(32);
            let z = o.c(0);
            let l = [o.bin(Bin::And, s, m32), o.bin(Bin::Shr, s, s32)];
            let mut r = [z; 2];
            for k in 0..2 {
                r[k] = if m == M::Cvttps2pi {
                    o.fop(FOp::F32ToI32Trunc, l[k], z)
                } else {
                    let d = o.fop(FOp::F32ToF64, l[k], z);
                    o.fop(FOp::F64ToI32Round, d, z)
                };
            }
            let v = pair32(o, r[0], r[1]);
            o.set_mm(mmr(i.op_register(0)), v);
        }
        M::Cvtpd2pi | M::Cvttpd2pi => {
            let s = src128(o, i, 1);
            o.mmx_state(false);
            let z = o.c(0);
            let lo = o.x_lo(s);
            let hi = o.x_hi(s);
            let op = if m == M::Cvttpd2pi {
                FOp::F64ToI32Trunc
            } else {
                FOp::F64ToI32Round
            };
            let a = o.fop(op, lo, z);
            let b = o.fop(op, hi, z);
            let v = pair32(o, a, b);
            o.set_mm(mmr(i.op_register(0)), v);
        }
        _ => return Flow::Unsupported,
    }
    Flow::Next
}
