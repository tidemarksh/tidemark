//! The meaning of the integer instructions, written once against [`Ops`]: data processing (immediate and register),
//! branches, and the loads and stores of general registers. Decoded from the A64 encoding tables of the Arm
//! Architecture Reference Manual (DDI 0487, C4 "A64 Instruction Set Encoding").
//!
//! System instructions, floating point and SIMD are left to the caller ([`Flow::Other`]).

use crate::mem::Priv;
use crate::ops::{Barrier, Bin, Cmp, Flow, Ops, Un, W};

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

fn bit(i: u32, n: u32) -> u32 {
    (i >> n) & 1
}

/// Sign-extend the low `n` bits of `v`.
fn sx(v: u32, n: u32) -> i64 {
    let s = 64 - n;
    ((v as i64) << s) >> s
}

/// The integer instruction `i` at `pc`.
pub fn exec<O: Ops>(o: &mut O, i: u32, pc: u64) -> Flow<O::V, O::B> {
    match bits(i, 28, 25) {
        0b1000 | 0b1001 => dp_imm(o, i, pc),
        0b1010 | 0b1011 => branch(o, i, pc),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => load_store(o, i, pc),
        0b0101 | 0b1101 => dp_reg(o, i),
        0b0111 | 0b1111 => Flow::Other,
        _ => Flow::Undefined,
    }
}

/// Write a result to Rd, or to SP when the instruction names SP for 31.
fn set_rd_sp<O: Ops>(o: &mut O, rd: u32, v: O::V) {
    if rd == 31 {
        o.set_sp(v)
    } else {
        o.set_x(rd, v)
    }
}

/// Write a result to Rd; 31 is the zero register (the write goes nowhere).
fn set_rd<O: Ops>(o: &mut O, rd: u32, v: O::V) {
    if rd != 31 {
        o.set_x(rd, v)
    }
}

/// Rn, or SP for 31.
fn rn_sp<O: Ops>(o: &mut O, rn: u32) -> O::V {
    if rn == 31 { o.sp() } else { o.x(rn) }
}

/// A register operand: 31 is the zero register.
fn r<O: Ops>(o: &mut O, n: u32) -> O::V {
    if n == 31 { o.c(0) } else { o.x(n) }
}

/// The logical immediate (and the bitfield masks) of DDI 0487's DecodeBitMasks: (wmask, tmask), or `None` for a
/// reserved encoding.
pub fn decode_bit_masks(
    n: u32,
    imms: u32,
    immr: u32,
    immediate: bool,
    width: u32,
) -> Option<(u64, u64)> {
    let combined = (n << 6) | (!imms & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 {
        return None;
    }
    let esize = 1u32 << len;
    if esize > width {
        return None;
    }
    let levels = esize - 1;
    if immediate && imms & levels == levels {
        return None;
    }
    let s = imms & levels;
    let rr = immr & levels;
    let d = s.wrapping_sub(rr) & levels;
    let emask = if esize == 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    };
    let ones = |k: u32| if k >= 64 { u64::MAX } else { (1u64 << k) - 1 };
    let welem = ones(s + 1) & emask;
    let telem = ones(d + 1) & emask;
    let ror = |x: u64, r: u32| {
        if r == 0 {
            x
        } else {
            ((x >> r) | (x << (esize - r))) & emask
        }
    };
    let rep = |e: u64| {
        let mut v = 0u64;
        let mut k = 0;
        while k < 64 {
            v |= e << k;
            k += esize;
        }
        v
    };
    let wm = if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    Some((rep(ror(welem, rr)) & wm, rep(telem) & wm))
}

fn dp_imm<O: Ops>(o: &mut O, i: u32, pc: u64) -> Flow<O::V, O::B> {
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let sf = bit(i, 31);
    let w = W::of(sf);
    match bits(i, 25, 23) {
        // ADR, ADRP
        0b000 | 0b001 => {
            let imm = sx((bits(i, 23, 5) << 2) | bits(i, 30, 29), 21);
            let v = if bit(i, 31) == 0 {
                pc.wrapping_add(imm as u64)
            } else {
                (pc & !0xfff).wrapping_add((imm << 12) as u64)
            };
            let v = o.code_addr(v);
            set_rd(o, rd, v);
        }
        // add/subtract (immediate)
        0b010 => {
            let sub = bit(i, 30) != 0;
            let s = bit(i, 29) != 0;
            let imm = (bits(i, 21, 10) as u64) << (12 * bit(i, 22));
            let a = rn_sp(o, rn);
            let b = o.c(imm);
            let v = if s {
                if sub {
                    let nb = o.c(!imm);
                    let one = o.c(1);
                    o.add_flags(w, a, nb, one)
                } else {
                    let zero = o.c(0);
                    o.add_flags(w, a, b, zero)
                }
            } else if sub {
                o.bin(Bin::Sub, w, a, b)
            } else {
                o.bin(Bin::Add, w, a, b)
            };
            if s {
                set_rd(o, rd, v)
            } else {
                set_rd_sp(o, rd, v)
            }
        }
        // logical (immediate)
        0b100 => {
            let n = bit(i, 22);
            if sf == 0 && n != 0 {
                return Flow::Undefined;
            }
            let Some((imm, _)) =
                decode_bit_masks(n, bits(i, 15, 10), bits(i, 21, 16), true, w.bits())
            else {
                return Flow::Undefined;
            };
            let a = r(o, rn);
            let b = o.c(imm);
            let opc = bits(i, 30, 29);
            let v = match opc {
                0b00 | 0b11 => o.bin(Bin::And, w, a, b),
                0b01 => o.bin(Bin::Orr, w, a, b),
                _ => o.bin(Bin::Eor, w, a, b),
            };
            if opc == 0b11 {
                o.logic_flags(w, v);
                set_rd(o, rd, v);
            } else {
                set_rd_sp(o, rd, v);
            }
        }
        // move wide (immediate)
        0b101 => {
            let opc = bits(i, 30, 29);
            let hw = bits(i, 22, 21);
            if opc == 0b01 || (sf == 0 && hw >= 2) {
                return Flow::Undefined;
            }
            let shift = hw * 16;
            let imm = (bits(i, 20, 5) as u64) << shift;
            let v = match opc {
                0b00 => o.c(!imm & w.mask()),
                0b10 => o.c(imm),
                _ => {
                    let old = r(o, rd);
                    let keep = o.c(!(0xffffu64 << shift) & w.mask());
                    let kept = o.bin(Bin::And, w, old, keep);
                    let ins = o.c(imm);
                    o.bin(Bin::Orr, w, kept, ins)
                }
            };
            set_rd(o, rd, v);
        }
        // bitfield
        0b110 => {
            let opc = bits(i, 30, 29);
            let n = bit(i, 22);
            let immr = bits(i, 21, 16);
            let imms = bits(i, 15, 10);
            if opc == 0b11 || n != sf || (sf == 0 && (immr >= 32 || imms >= 32)) {
                return Flow::Undefined;
            }
            let Some((wmask, tmask)) = decode_bit_masks(n, imms, immr, false, w.bits()) else {
                return Flow::Undefined;
            };
            let src = r(o, rn);
            let dst = match opc {
                0b01 => r(o, rd),
                _ => o.c(0),
            };
            // bot = (dst AND NOT wmask) OR (ROR(src, R) AND wmask)
            let rot = if immr == 0 {
                src
            } else {
                let k = o.c(immr as u64);
                o.bin(Bin::Ror, w, src, k)
            };
            let wm = o.c(wmask);
            let nwm = o.c(!wmask & w.mask());
            let d1 = o.bin(Bin::And, w, dst, nwm);
            let r1 = o.bin(Bin::And, w, rot, wm);
            let bot = o.bin(Bin::Orr, w, d1, r1);
            // top = SBFM: the sign bit S of src repeated; otherwise dst
            let top = if opc == 0b00 {
                let up = o.c((63 - imms) as u64);
                let t = o.bin(Bin::Lsl, W::W64, src, up);
                let down = o.c(63);
                let t = o.bin(Bin::Asr, W::W64, t, down);
                let m = o.c(w.mask());
                o.bin(Bin::And, W::W64, t, m)
            } else {
                dst
            };
            let tm = o.c(tmask);
            let ntm = o.c(!tmask & w.mask());
            let t1 = o.bin(Bin::And, w, top, ntm);
            let b1 = o.bin(Bin::And, w, bot, tm);
            let v = o.bin(Bin::Orr, w, t1, b1);
            set_rd(o, rd, v);
        }
        // add/subtract (immediate, with tags): Armv8.5
        0b011 => return Flow::Undefined,
        // extract (EXTR)
        _ => {
            let op21 = bits(i, 30, 29);
            let n = bit(i, 22);
            let o0 = bit(i, 21);
            let imms = bits(i, 15, 10);
            if op21 != 0 || o0 != 0 || n != sf || (sf == 0 && imms >= 32) {
                return Flow::Undefined;
            }
            let hi = r(o, rn);
            let lo = r(o, bits(i, 20, 16));
            let v = if imms == 0 {
                // (the low word of Rm for a 32-bit EXTR)
                let z = o.c(0);
                o.bin(Bin::Orr, w, lo, z)
            } else {
                let a = o.c(imms as u64);
                let l = o.bin(Bin::Lsr, w, lo, a);
                let b = o.c((w.bits() - imms) as u64);
                let h = o.bin(Bin::Lsl, w, hi, b);
                o.bin(Bin::Orr, w, l, h)
            };
            set_rd(o, rd, v);
        }
    }
    Flow::Next
}

fn branch<O: Ops>(o: &mut O, i: u32, pc: u64) -> Flow<O::V, O::B> {
    // unconditional branch (immediate): B, BL
    if bits(i, 30, 26) == 0b00101 {
        let target = pc.wrapping_add((sx(bits(i, 25, 0), 26) << 2) as u64);
        if bit(i, 31) == 0 {
            return Flow::Branch(target);
        }
        let ret = o.code_addr(pc.wrapping_add(4));
        o.set_x(30, ret);
        return Flow::Call(target);
    }
    // compare and branch: CBZ, CBNZ
    if bits(i, 30, 25) == 0b011010 {
        let w = W::of(bit(i, 31));
        let t = r(o, bits(i, 4, 0));
        let m = o.c(w.mask());
        let t = o.bin(Bin::And, W::W64, t, m);
        let z = o.c(0);
        let c = o.cmp(if bit(i, 24) == 0 { Cmp::Eq } else { Cmp::Ne }, t, z);
        return Flow::CondBranch(c, pc.wrapping_add((sx(bits(i, 23, 5), 19) << 2) as u64));
    }
    // test and branch: TBZ, TBNZ
    if bits(i, 30, 25) == 0b011011 {
        let b = (bit(i, 31) << 5) | bits(i, 23, 19);
        let t = r(o, bits(i, 4, 0));
        let m = o.c(1u64 << b);
        let t = o.bin(Bin::And, W::W64, t, m);
        let z = o.c(0);
        let c = o.cmp(if bit(i, 24) == 0 { Cmp::Eq } else { Cmp::Ne }, t, z);
        return Flow::CondBranch(c, pc.wrapping_add((sx(bits(i, 18, 5), 14) << 2) as u64));
    }
    // conditional branch (immediate): B.cond
    if bits(i, 31, 24) == 0b0101_0100 {
        if bit(i, 4) != 0 {
            return Flow::Undefined;
        }
        let c = o.cond(bits(i, 3, 0));
        return Flow::CondBranch(c, pc.wrapping_add((sx(bits(i, 23, 5), 19) << 2) as u64));
    }
    // unconditional branch (register): BR, BLR, RET (ERET is a system instruction)
    if bits(i, 31, 25) == 0b110_1011 {
        let opc = bits(i, 24, 21);
        if bits(i, 20, 16) != 0b11111 || bits(i, 15, 10) != 0 || bits(i, 4, 0) != 0 {
            return if opc == 0b0100 {
                Flow::Other
            } else {
                Flow::Undefined
            };
        }
        let target = r(o, bits(i, 9, 5));
        return match opc {
            0b0000 => Flow::Jump(target),
            0b0001 => {
                let ret = o.code_addr(pc.wrapping_add(4));
                o.set_x(30, ret);
                Flow::CallInd(target)
            }
            0b0010 => Flow::Ret(target),
            0b0100 => Flow::Other,
            _ => Flow::Undefined,
        };
    }
    // exception generation, system instructions: the caller's, but for the barriers and CLREX
    if bits(i, 31, 12) == 0b1101_0101_0000_0011_0011 && bits(i, 4, 0) == 0b11111 {
        match bits(i, 7, 5) {
            0b010 => {
                o.clear_exclusive();
                return Flow::Next;
            }
            0b100 | 0b101 => {
                o.barrier(Barrier::Full);
                return Flow::Next;
            }
            0b110 => {
                o.barrier(Barrier::Instructions);
                return Flow::Next;
            }
            _ => return Flow::Undefined,
        }
    }
    if bits(i, 31, 24) == 0b1101_0100 || bits(i, 31, 22) == 0b11_0101_0100 {
        return Flow::Other;
    }
    Flow::Undefined
}

/// The register Rm shifted (shift type 0 LSL, 1 LSR, 2 ASR, 3 ROR) by `amount`.
fn shifted<O: Ops>(o: &mut O, w: W, rm: u32, shift: u32, amount: u32) -> O::V {
    let v = r(o, rm);
    if amount == 0 {
        // (the operand of a 32-bit operation is the low word: the operation itself drops the rest)
        return v;
    }
    let a = o.c(amount as u64);
    let op = match shift {
        0 => Bin::Lsl,
        1 => Bin::Lsr,
        2 => Bin::Asr,
        _ => Bin::Ror,
    };
    o.bin(op, w, v, a)
}

/// The register Rm extended (UXTB .. SXTX) and shifted left by `amount` (0..4).
fn extended<O: Ops>(o: &mut O, rm: u32, option: u32, amount: u32) -> O::V {
    let v = r(o, rm);
    let size = 8 << (option & 3);
    let v = if option & 4 != 0 {
        if size == 64 { v } else { o.sext(v, size) }
    } else if size == 64 {
        v
    } else {
        let m = o.c((1u64 << size) - 1);
        o.bin(Bin::And, W::W64, v, m)
    };
    if amount == 0 {
        v
    } else {
        let a = o.c(amount as u64);
        o.bin(Bin::Lsl, W::W64, v, a)
    }
}

/// ADD, ADDS, SUB, SUBS of `a` and `b`.
fn add_sub<O: Ops>(o: &mut O, w: W, sub: bool, set: bool, a: O::V, b: O::V) -> O::V {
    if set {
        if sub {
            let m = o.c(w.mask());
            let nb = o.bin(Bin::Eor, w, b, m);
            let one = o.c(1);
            o.add_flags(w, a, nb, one)
        } else {
            let zero = o.c(0);
            o.add_flags(w, a, b, zero)
        }
    } else {
        o.bin(if sub { Bin::Sub } else { Bin::Add }, w, a, b)
    }
}

fn dp_reg<O: Ops>(o: &mut O, i: u32) -> Flow<O::V, O::B> {
    let sf = bit(i, 31);
    let w = W::of(sf);
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let rm = bits(i, 20, 16);
    let op1 = bit(i, 28);
    let op2 = bits(i, 24, 21);
    if op1 == 0 {
        if bit(i, 24) == 0 {
            // logical (shifted register)
            let imm6 = bits(i, 15, 10);
            if sf == 0 && imm6 >= 32 {
                return Flow::Undefined;
            }
            let mut b = shifted(o, w, rm, bits(i, 23, 22), imm6);
            if bit(i, 21) != 0 {
                let m = o.c(w.mask());
                b = o.bin(Bin::Eor, w, b, m);
            }
            let a = r(o, rn);
            let opc = bits(i, 30, 29);
            let v = match opc {
                0b00 | 0b11 => o.bin(Bin::And, w, a, b),
                0b01 => o.bin(Bin::Orr, w, a, b),
                _ => o.bin(Bin::Eor, w, a, b),
            };
            if opc == 0b11 {
                o.logic_flags(w, v);
            }
            set_rd(o, rd, v);
            return Flow::Next;
        }
        let sub = bit(i, 30) != 0;
        let set = bit(i, 29) != 0;
        if bit(i, 21) == 0 {
            // add/subtract (shifted register)
            let shift = bits(i, 23, 22);
            let imm6 = bits(i, 15, 10);
            if shift == 3 || (sf == 0 && imm6 >= 32) {
                return Flow::Undefined;
            }
            let b = shifted(o, w, rm, shift, imm6);
            let a = r(o, rn);
            let v = add_sub(o, w, sub, set, a, b);
            set_rd(o, rd, v);
        } else {
            // add/subtract (extended register)
            let imm3 = bits(i, 12, 10);
            if bits(i, 23, 22) != 0 || imm3 > 4 {
                return Flow::Undefined;
            }
            let b = extended(o, rm, bits(i, 15, 13), imm3);
            let a = rn_sp(o, rn);
            let v = add_sub(o, w, sub, set, a, b);
            if set {
                set_rd(o, rd, v)
            } else {
                set_rd_sp(o, rd, v)
            }
        }
        return Flow::Next;
    }
    match op2 {
        // add/subtract with carry
        0b0000 => {
            if bits(i, 15, 10) != 0 {
                return Flow::Undefined;
            }
            let sub = bit(i, 30) != 0;
            let set = bit(i, 29) != 0;
            let a = r(o, rn);
            let mut b = r(o, rm);
            if sub {
                let m = o.c(w.mask());
                b = o.bin(Bin::Eor, w, b, m);
            }
            let c = o.carry();
            let v = if set {
                o.add_flags(w, a, b, c)
            } else {
                let t = o.bin(Bin::Add, w, a, b);
                o.bin(Bin::Add, w, t, c)
            };
            set_rd(o, rd, v);
        }
        // conditional compare (register, immediate)
        0b0010 => {
            if bit(i, 29) == 0 || bit(i, 10) != 0 || bit(i, 4) != 0 {
                return Flow::Undefined;
            }
            let c = o.cond(bits(i, 15, 12));
            let a = r(o, rn);
            let b = if bit(i, 11) != 0 {
                o.c(rm as u64)
            } else {
                r(o, rm)
            };
            let imm = o.c((bits(i, 3, 0) as u64) << 28);
            // CCMN adds, CCMP subtracts
            add_sub(o, w, bit(i, 30) != 0, true, a, b);
            let f = o.nzcv();
            let f = o.select(c, f, imm);
            o.set_nzcv(f);
        }
        // conditional select
        0b0100 => {
            if bit(i, 29) != 0 || bit(i, 11) != 0 {
                return Flow::Undefined;
            }
            let c = o.cond(bits(i, 15, 12));
            let a = r(o, rn);
            let mut b = r(o, rm);
            match (bit(i, 30), bit(i, 10)) {
                (0, 0) => {}
                (0, _) => {
                    let one = o.c(1);
                    b = o.bin(Bin::Add, w, b, one);
                }
                (_, 0) => {
                    let m = o.c(w.mask());
                    b = o.bin(Bin::Eor, w, b, m);
                }
                _ => {
                    let z = o.c(0);
                    b = o.bin(Bin::Sub, w, z, b);
                }
            }
            let m = o.c(w.mask());
            let a = o.bin(Bin::And, W::W64, a, m);
            let b = o.bin(Bin::And, W::W64, b, m);
            let v = o.select(c, a, b);
            set_rd(o, rd, v);
        }
        0b0110 => {
            if bit(i, 29) != 0 {
                return Flow::Undefined;
            }
            if bit(i, 30) == 0 {
                // data processing (2 source)
                let a = r(o, rn);
                let b = r(o, rm);
                let op = match bits(i, 15, 10) {
                    0b000010 => Bin::UDiv,
                    0b000011 => Bin::SDiv,
                    0b001000 => Bin::Lsl,
                    0b001001 => Bin::Lsr,
                    0b001010 => Bin::Asr,
                    0b001011 => Bin::Ror,
                    _ => return Flow::Undefined,
                };
                let v = o.bin(op, w, a, b);
                set_rd(o, rd, v);
            } else {
                // data processing (1 source)
                if bits(i, 20, 16) != 0 {
                    return Flow::Undefined;
                }
                let op = match (bits(i, 15, 10), sf) {
                    (0b000000, _) => Un::Rbit,
                    (0b000001, _) => Un::Rev16,
                    (0b000010, 0) => Un::Rev,
                    (0b000010, _) => Un::Rev32,
                    (0b000011, 1) => Un::Rev,
                    (0b000100, _) => Un::Clz,
                    (0b000101, _) => Un::Cls,
                    _ => return Flow::Undefined,
                };
                let a = r(o, rn);
                let v = o.un(op, w, a);
                set_rd(o, rd, v);
            }
        }
        // data processing (3 source)
        0b1000..=0b1111 => {
            if bits(i, 30, 29) != 0 {
                return Flow::Undefined;
            }
            let ra = bits(i, 14, 10);
            let sub = bit(i, 15) != 0;
            let a = r(o, rn);
            let b = r(o, rm);
            let v = match (bits(i, 23, 21), sf) {
                (0b000, _) => {
                    let p = o.bin(Bin::Mul, w, a, b);
                    let acc = r(o, ra);
                    o.bin(if sub { Bin::Sub } else { Bin::Add }, w, acc, p)
                }
                (0b001, 1) | (0b101, 1) => {
                    // SMADDL, SMSUBL, UMADDL, UMSUBL: 32 x 32 -> 64
                    let (x, y) = if bits(i, 23, 21) == 0b001 {
                        (o.sext(a, 32), o.sext(b, 32))
                    } else {
                        let m = o.c(0xffff_ffff);
                        (o.bin(Bin::And, W::W64, a, m), o.bin(Bin::And, W::W64, b, m))
                    };
                    let p = o.bin(Bin::Mul, W::W64, x, y);
                    let acc = r(o, ra);
                    o.bin(if sub { Bin::Sub } else { Bin::Add }, W::W64, acc, p)
                }
                // (Ra should be all ones: another value is undefined here, as in QEMU; the architecture leaves
                // either that or executing it)
                (0b010, 1) if !sub && ra == 31 => o.bin(Bin::SMulH, W::W64, a, b),
                (0b110, 1) if !sub && ra == 31 => o.bin(Bin::UMulH, W::W64, a, b),
                _ => return Flow::Undefined,
            };
            set_rd(o, rd, v);
        }
        _ => return Flow::Undefined,
    }
    Flow::Next
}

/// The base address of a load or store: Rn or SP.
fn base<O: Ops>(o: &mut O, rn: u32) -> O::V {
    if rn == 31 { o.sp_base() } else { o.x(rn) }
}

fn set_base<O: Ops>(o: &mut O, rn: u32, v: O::V) {
    if rn == 31 {
        o.set_sp(v)
    } else {
        o.set_x(rn, v)
    }
}

/// A load of `size` bytes into Rt: zero-extended, or sign-extended to 64 (`sx64`) or 32 bits (`sx32`).
fn load_into<O: Ops>(o: &mut O, addr: O::V, size: u32, sign: Option<W>, p: Priv) -> O::V {
    let v = o.load(addr, size, p, false);
    match sign {
        None => v,
        Some(w) => {
            let v = o.sext(v, size * 8);
            let m = o.c(w.mask());
            o.bin(Bin::And, W::W64, v, m)
        }
    }
}

fn load_store<O: Ops>(o: &mut O, i: u32, pc: u64) -> Flow<O::V, O::B> {
    let rt = bits(i, 4, 0);
    // SIMD and floating-point registers: the caller's
    if bit(i, 26) != 0 {
        return Flow::Other;
    }
    match bits(i, 29, 27) {
        // load/store exclusive, load-acquire, store-release
        0b001 if bits(i, 25, 24) == 0 => exclusive(o, i),
        // load register (literal)
        0b011 if bits(i, 25, 24) == 0 => {
            let addr = pc.wrapping_add((sx(bits(i, 23, 5), 19) << 2) as u64);
            let a = o.code_addr(addr);
            let v = match bits(i, 31, 30) {
                0b00 => load_into(o, a, 4, None, Priv::Current),
                0b01 => load_into(o, a, 8, None, Priv::Current),
                0b10 => load_into(o, a, 4, Some(W::W64), Priv::Current),
                // PRFM: a hint
                _ => return Flow::Next,
            };
            set_rd(o, rt, v);
            Flow::Next
        }
        // load/store pair
        0b101 => pair(o, i),
        0b111 => single(o, i),
        _ => Flow::Undefined,
    }
}

fn exclusive<O: Ops>(o: &mut O, i: u32) -> Flow<O::V, O::B> {
    let size = 1u32 << bits(i, 31, 30);
    let o2 = bit(i, 23);
    let l = bit(i, 22) != 0;
    let o1 = bit(i, 21);
    let rs = bits(i, 20, 16);
    let o0 = bit(i, 15);
    let rt2 = bits(i, 14, 10);
    let rt = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    match (o2, o1) {
        // load-acquire, store-release register (LDAR, STLR); LDLAR and STLLR (o0 = 0) are Armv8.1
        // (Rs and Rt2 should be all ones: here, as in QEMU, other values make the load-acquire and store-release
        // undefined, and are ignored by the exclusives; the architecture leaves either)
        (1, 0) => {
            if o0 == 0 || rs != 0b11111 || rt2 != 0b11111 {
                return Flow::Undefined;
            }
            let a = base(o, rn);
            if l {
                let v = o.load(a, size, Priv::Current, true);
                o.barrier(Barrier::Full);
                set_rd(o, rt, v);
            } else {
                o.barrier(Barrier::Full);
                let v = r(o, rt);
                o.store(a, size, v, Priv::Current, true);
            }
            Flow::Next
        }
        // exclusive register (o1 = 0) or pair (o1 = 1)
        (0, _) => {
            let is_pair = o1 != 0;
            if is_pair && size < 4 {
                return Flow::Undefined;
            }
            let total = if is_pair { size * 2 } else { size };
            let a = base(o, rn);
            if l {
                let (lo, hi) = o.load_exclusive(a, total, is_pair);
                if o0 != 0 {
                    o.barrier(Barrier::Full);
                }
                set_rd(o, rt, lo);
                if is_pair {
                    set_rd(o, rt2, hi);
                }
            } else {
                if o0 != 0 {
                    o.barrier(Barrier::Full);
                }
                let lo = r(o, rt);
                let hi = if is_pair { r(o, rt2) } else { o.c(0) };
                let status = o.store_exclusive(a, total, is_pair, lo, hi);
                set_rd(o, rs, status);
            }
            Flow::Next
        }
        // compare and swap: Armv8.1
        _ => Flow::Undefined,
    }
}

fn pair<O: Ops>(o: &mut O, i: u32) -> Flow<O::V, O::B> {
    let opc = bits(i, 31, 30);
    let mode = bits(i, 25, 23);
    let l = bit(i, 22) != 0;
    let rt = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let rt2 = bits(i, 14, 10);
    // 32-bit, LDPSW, 64-bit
    let (size, signed) = match (opc, l) {
        (0b00, _) => (4, false),
        (0b01, true) if mode != 0b000 => (4, true),
        (0b10, _) => (8, false),
        _ => return Flow::Undefined,
    };
    let off = sx(bits(i, 21, 15), 7) * size as i64;
    let b = base(o, rn);
    let k = o.c(off as u64);
    let shifted = o.bin(Bin::Add, W::W64, b, k);
    let (addr, wb) = match mode {
        0b000 | 0b010 => (shifted, None),
        0b001 => (b, Some(shifted)),
        0b011 => (shifted, Some(shifted)),
        _ => return Flow::Undefined,
    };
    let sz = o.c(size as u64);
    let addr2 = o.bin(Bin::Add, W::W64, addr, sz);
    if l {
        let sign = if signed { Some(W::W64) } else { None };
        let v1 = load_into(o, addr, size, sign, Priv::Current);
        let v2 = load_into(o, addr2, size, sign, Priv::Current);
        // (a base register that is also loaded gets the writeback, as in QEMU; the architecture leaves the choice)
        set_rd(o, rt, v1);
        set_rd(o, rt2, v2);
        if let Some(v) = wb {
            set_base(o, rn, v);
        }
    } else {
        let v1 = r(o, rt);
        let v2 = r(o, rt2);
        o.store(addr, size, v1, Priv::Current, false);
        o.store(addr2, size, v2, Priv::Current, false);
        if let Some(v) = wb {
            set_base(o, rn, v);
        }
    }
    Flow::Next
}

/// Load/store register: unsigned immediate, unscaled, pre- and post-indexed, unprivileged, register offset.
fn single<O: Ops>(o: &mut O, i: u32) -> Flow<O::V, O::B> {
    let sizebits = bits(i, 31, 30);
    let size = 1u32 << sizebits;
    let opc = bits(i, 23, 22);
    let rt = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let mut p = Priv::Current;
    // (whether the encoding is allocated, before anything is done with the address)
    let prefetch = sizebits == 3 && opc == 2;
    let unpriv_form = bit(i, 24) == 0 && bit(i, 21) == 0 && bits(i, 11, 10) == 0b10;
    let indexed = bit(i, 24) == 0 && bit(i, 21) == 0 && bits(i, 11, 10) & 1 != 0;
    let sign = match (opc, sizebits) {
        (0b00, _) | (0b01, _) => None,
        (0b10, 0..=2) => Some(W::W64),
        (0b11, 0..=1) => Some(W::W32),
        _ if prefetch => None,
        _ => return Flow::Undefined,
    };
    if prefetch && (unpriv_form || indexed) {
        return Flow::Undefined;
    }
    if bit(i, 24) == 0 && bit(i, 21) != 0 && (bits(i, 11, 10) != 0b10 || bits(i, 15, 13) & 2 == 0) {
        return Flow::Undefined;
    }
    let b = base(o, rn);
    let (addr, wb) = if bit(i, 24) != 0 {
        // unsigned immediate, scaled
        let k = o.c((bits(i, 21, 10) as u64) << sizebits);
        (o.bin(Bin::Add, W::W64, b, k), None)
    } else if bit(i, 21) == 0 {
        let k = o.c(sx(bits(i, 20, 12), 9) as u64);
        let a = o.bin(Bin::Add, W::W64, b, k);
        match bits(i, 11, 10) {
            0b00 => (a, None),
            0b01 => (b, Some(a)),
            0b10 => {
                p = Priv::Unprivileged;
                (a, None)
            }
            _ => (a, Some(a)),
        }
    } else if bits(i, 11, 10) == 0b10 {
        // register offset: option (UXTW 010, LSL 011, SXTW 110, SXTX 111), S scales by the size
        let option = bits(i, 15, 13);
        let amount = if bit(i, 12) != 0 { sizebits } else { 0 };
        let off = extended(o, bits(i, 20, 16), option, amount);
        (o.bin(Bin::Add, W::W64, b, off), None)
    } else {
        // atomic memory operations (Armv8.1), pointer authentication loads (Armv8.3)
        return Flow::Undefined;
    };
    // (the unprivileged forms are LDTR and STTR at EL1; at EL0 they are the plain ones)
    match opc {
        0b00 => {
            let v = r(o, rt);
            o.store(addr, size, v, p, false);
            if let Some(v) = wb {
                set_base(o, rn, v);
            }
        }
        // PRFM, PRFUM: hints
        _ if prefetch => {}
        _ => {
            let v = load_into(o, addr, size, sign, p);
            set_rd(o, rt, v);
            if let Some(v) = wb {
                set_base(o, rn, v);
            }
        }
    }
    Flow::Next
}
