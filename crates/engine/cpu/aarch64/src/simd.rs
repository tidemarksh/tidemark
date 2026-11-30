//! Advanced SIMD (DDI 0487 C4.1.95 and its subsections, Armv8.0 without half-precision arithmetic, the dot products
//! or the cryptographic extension): vector and scalar data processing on V0..V31, and the loads and stores of
//! structures (LD1..LD4, ST1..ST4, their single-structure and replicating forms).

use crate::arch::ArchState;
use crate::exc::Exception;
use crate::fp::{bit, bits, scalar, set_scalar};
use crate::fpu::{CmpKind, Fpu, Op, Prec, Rm, flag};
use crate::mem::Memory;

fn elem(v: u128, idx: u32, esize: u32) -> u64 {
    let m = if esize == 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    };
    (v >> (idx * esize)) as u64 & m
}

fn set_elem(v: &mut u128, idx: u32, esize: u32, x: u64) {
    let m: u128 = if esize == 64 {
        u64::MAX as u128
    } else {
        (1u128 << esize) - 1
    };
    let sh = idx * esize;
    *v = (*v & !(m << sh)) | (((x as u128) & m) << sh);
}

fn sext(v: u64, bits: u32) -> i64 {
    if bits == 64 {
        v as i64
    } else {
        let s = 64 - bits;
        ((v << s) as i64) >> s
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

/// Saturate the integer `v` to `bits` bits, signed or unsigned; QC on saturation.
fn sat(fpu: &mut Fpu, v: i128, bits: u32, unsigned: bool) -> u64 {
    let (lo, hi): (i128, i128) = if unsigned {
        (0, (1i128 << bits) - 1)
    } else {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    };
    if v < lo || v > hi {
        fpu.raise(flag::QC);
    }
    (v.clamp(lo, hi) as u64) & mask(bits)
}

/// The value of element `x` as an integer, signed or unsigned.
fn int(x: u64, esize: u32, unsigned: bool) -> i128 {
    if unsigned {
        x as i128
    } else {
        sext(x, esize) as i128
    }
}

fn fprec(sz: u32) -> Prec {
    if sz == 0 { Prec::S } else { Prec::D }
}

/// Write a vector result: the low 64 bits only (the rest zero) unless Q.
fn set_vec(st: &mut ArchState, rd: u32, v: u128, q: bool) {
    st.v[rd as usize] = if q { v } else { v & u64::MAX as u128 };
}

/// The vector or scalar Advanced SIMD instruction `i` (data processing). `false`: undefined.
pub fn exec(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let is_scalar = bits(i, 31, 30) == 0b01 && bit(i, 28) == 1;
    if bit(i, 31) != 0 || (bit(i, 28) == 1 && !is_scalar) {
        return false;
    }
    if is_scalar {
        return scalar_simd(st, fpu, i);
    }
    // vector (op0 0xx0)
    let b2924 = bits(i, 29, 24);
    if bits(i, 28, 24) == 0b01110 {
        if bits(i, 23, 21) == 0b000 && bit(i, 15) == 0 && bit(i, 10) == 1 {
            return copy(st, i);
        }
        if b2924 == 0b001110 && bit(i, 21) == 0 && bit(i, 15) == 0 {
            return match bits(i, 11, 10) {
                0b00 => table(st, i),
                0b10 => permute(st, i),
                _ => false,
            };
        }
        if b2924 == 0b101110 && bit(i, 21) == 0 && bit(i, 15) == 0 && bit(i, 10) == 0 {
            return extract(st, i);
        }
        if bit(i, 21) == 1 {
            if bits(i, 20, 17) == 0b0000 && bits(i, 11, 10) == 0b10 {
                return two_misc(st, fpu, i, false);
            }
            if bits(i, 20, 17) == 0b1000 && bits(i, 11, 10) == 0b10 {
                return across(st, fpu, i);
            }
            if bit(i, 10) == 1 {
                return three_same(st, fpu, i, false);
            }
            if bits(i, 11, 10) == 0b00 {
                return three_diff(st, fpu, i, false);
            }
        }
        return false;
    }
    if bits(i, 28, 23) == 0b011110 && bit(i, 10) == 1 {
        return if bits(i, 22, 19) == 0 {
            modified_imm(st, i)
        } else {
            shift_imm(st, fpu, i, false)
        };
    }
    if bits(i, 28, 24) == 0b01111 && bit(i, 10) == 0 {
        return by_element(st, fpu, i, false);
    }
    false
}

fn scalar_simd(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    if bits(i, 28, 21) == 0b1111_0000 && bit(i, 15) == 0 && bit(i, 10) == 1 {
        // DUP (element), scalar: op 0, imm4 0
        if bit(i, 29) != 0 || bits(i, 14, 11) != 0 {
            return false;
        }
        let imm5 = bits(i, 20, 16);
        if imm5 & 0xf == 0 {
            return false;
        }
        let size = imm5.trailing_zeros();
        let esize = 8 << size;
        let idx = imm5 >> (size + 1);
        let v = elem(st.v[bits(i, 9, 5) as usize], idx, esize);
        set_scalar(st, bits(i, 4, 0), v, esize);
        return true;
    }
    if bits(i, 28, 24) == 0b11110 && bit(i, 21) == 1 {
        if bits(i, 20, 17) == 0b0000 && bits(i, 11, 10) == 0b10 {
            return two_misc(st, fpu, i, true);
        }
        if bits(i, 20, 17) == 0b1000 && bits(i, 11, 10) == 0b10 {
            return scalar_pairwise(st, fpu, i);
        }
        if bit(i, 10) == 1 {
            return three_same(st, fpu, i, true);
        }
        if bits(i, 11, 10) == 0b00 {
            return three_diff(st, fpu, i, true);
        }
        return false;
    }
    if bits(i, 28, 23) == 0b111110 && bit(i, 10) == 1 && bits(i, 22, 19) != 0 {
        return shift_imm(st, fpu, i, true);
    }
    if bits(i, 28, 24) == 0b11111 && bit(i, 10) == 0 {
        return by_element(st, fpu, i, true);
    }
    false
}

/// Integer ops of the three-same group on one pair of elements.
#[derive(Clone, Copy, PartialEq, Eq)]
enum I3 {
    Hadd,
    Rhadd,
    Hsub,
    Qadd,
    Qsub,
    Cmgt,
    Cmge,
    Sshl,
    Qshl,
    Rshl,
    Qrshl,
    Max,
    Min,
    Abd,
    Aba,
    Add,
    Sub,
    Cmtst,
    Cmeq,
    Mla,
    Mls,
    Mul,
    Pmul,
    Qdmulh,
    Qrdmulh,
}

/// A shift by a signed register amount (SSHL, USHL and their rounding and saturating forms), as the pseudocode
/// computes it with unbounded integers: the amount is the signed low byte of the second operand.
fn shl_reg(
    fpu: &mut Fpu,
    x: u64,
    amount: u64,
    esize: u32,
    unsigned: bool,
    round: bool,
    saturate: bool,
) -> u64 {
    let s = amount as u8 as i8 as i32;
    let v = int(x, esize, unsigned);
    let r: i128 = if s >= 0 {
        let s = s as u32;
        if s >= esize {
            // every bit shifted out: zero, or saturated when it was not zero
            if !saturate || v == 0 {
                return 0;
            }
            if v > 0 { i128::MAX } else { i128::MIN }
        } else {
            v << s
        }
    } else {
        let n = (-s) as u32;
        if n >= 127 {
            if round || v >= 0 { 0 } else { -1 }
        } else {
            let rnd = if round { 1i128 << (n - 1) } else { 0 };
            (v + rnd) >> n
        }
    };
    if saturate {
        sat(fpu, r, esize, unsigned)
    } else {
        (r as u64) & mask(esize)
    }
}

/// CLS: the bits after the sign bit equal to it.
fn cls(x: u64, esize: u32) -> u64 {
    let sign = x >> (esize - 1) & 1;
    let mut c = 0;
    for b in (0..esize - 1).rev() {
        if x >> b & 1 != sign {
            break;
        }
        c += 1;
    }
    c
}

fn int3(fpu: &mut Fpu, op: I3, a: u64, b: u64, d: u64, esize: u32, u: bool) -> u64 {
    let (x, y) = (int(a, esize, u), int(b, esize, u));
    let m = mask(esize);
    match op {
        I3::Hadd => ((x + y) >> 1) as u64 & m,
        I3::Rhadd => ((x + y + 1) >> 1) as u64 & m,
        I3::Hsub => ((x - y) >> 1) as u64 & m,
        I3::Qadd => sat(fpu, x + y, esize, u),
        I3::Qsub => sat(fpu, x - y, esize, u),
        I3::Cmgt => {
            if x > y {
                m
            } else {
                0
            }
        }
        I3::Cmge => {
            if x >= y {
                m
            } else {
                0
            }
        }
        I3::Sshl => shl_reg(fpu, a, b, esize, u, false, false),
        I3::Qshl => shl_reg(fpu, a, b, esize, u, false, true),
        I3::Rshl => shl_reg(fpu, a, b, esize, u, true, false),
        I3::Qrshl => shl_reg(fpu, a, b, esize, u, true, true),
        I3::Max => x.max(y) as u64 & m,
        I3::Min => x.min(y) as u64 & m,
        I3::Abd => (x - y).unsigned_abs() as u64 & m,
        I3::Aba => (d as u128 + (x - y).unsigned_abs()) as u64 & m,
        I3::Add => a.wrapping_add(b) & m,
        I3::Sub => a.wrapping_sub(b) & m,
        I3::Cmtst => {
            if a & b != 0 {
                m
            } else {
                0
            }
        }
        I3::Cmeq => {
            if a == b {
                m
            } else {
                0
            }
        }
        I3::Mla => d.wrapping_add(a.wrapping_mul(b)) & m,
        I3::Mls => d.wrapping_sub(a.wrapping_mul(b)) & m,
        I3::Mul => a.wrapping_mul(b) & m,
        I3::Pmul => {
            let mut r = 0u64;
            for k in 0..esize {
                if b >> k & 1 != 0 {
                    r ^= a << k;
                }
            }
            r & m
        }
        I3::Qdmulh | I3::Qrdmulh => {
            let (x, y) = (sext(a, esize) as i128, sext(b, esize) as i128);
            let round = if op == I3::Qrdmulh {
                1i128 << (esize - 1)
            } else {
                0
            };
            sat(fpu, (2 * x * y + round) >> esize, esize, false)
        }
    }
}

/// The three-same group (vector and scalar).
fn three_same(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0 || is_scalar;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 11);
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let (a, b, d) = (st.v[rn as usize], st.v[rm as usize], st.v[rd as usize]);
    if opcode >= 0b11000 {
        return fp3(st, fpu, i, is_scalar);
    }
    // logical (AND, BIC, ORR, ORN, EOR, BSL, BIT, BIF)
    if opcode == 0b00011 {
        if is_scalar {
            return false;
        }
        let r = match (u, size) {
            (false, 0) => a & b,
            (false, 1) => a & !b,
            (false, 2) => a | b,
            (false, _) => a | !b,
            (true, 0) => a ^ b,
            (true, 1) => (d & a) | (!d & b),
            (true, 2) => (d & !b) | (a & b),
            (true, _) => (d & b) | (a & !b),
        };
        set_vec(st, rd, r, q);
        return true;
    }
    let op = match (opcode, u) {
        (0b00000, _) => I3::Hadd,
        (0b00001, _) => I3::Qadd,
        (0b00010, _) => I3::Rhadd,
        (0b00100, _) => I3::Hsub,
        (0b00101, _) => I3::Qsub,
        (0b00110, _) => I3::Cmgt,
        (0b00111, _) => I3::Cmge,
        (0b01000, _) => I3::Sshl,
        (0b01001, _) => I3::Qshl,
        (0b01010, _) => I3::Rshl,
        (0b01011, _) => I3::Qrshl,
        (0b01100, _) => I3::Max,
        (0b01101, _) => I3::Min,
        (0b01110, _) => I3::Abd,
        (0b01111, _) => I3::Aba,
        (0b10000, false) => I3::Add,
        (0b10000, true) => I3::Sub,
        (0b10001, false) => I3::Cmtst,
        (0b10001, true) => I3::Cmeq,
        (0b10010, false) => I3::Mla,
        (0b10010, true) => I3::Mls,
        (0b10011, false) => I3::Mul,
        (0b10011, true) => I3::Pmul,
        (0b10110, false) => I3::Qdmulh,
        (0b10110, true) => I3::Qrdmulh,
        (0b10100 | 0b10101 | 0b10111, _) => return !is_scalar && pairwise3(st, i),
        _ => return false,
    };
    let esize = 8u32 << size;
    // which element sizes each operation has
    let ok = if is_scalar {
        match op {
            I3::Qadd | I3::Qsub | I3::Qshl | I3::Qrshl => true,
            I3::Qdmulh | I3::Qrdmulh => size == 1 || size == 2,
            I3::Cmgt
            | I3::Cmge
            | I3::Sshl
            | I3::Rshl
            | I3::Add
            | I3::Sub
            | I3::Cmtst
            | I3::Cmeq => size == 3,
            _ => false,
        }
    } else {
        let no64 = matches!(
            op,
            I3::Hadd
                | I3::Rhadd
                | I3::Hsub
                | I3::Max
                | I3::Min
                | I3::Abd
                | I3::Aba
                | I3::Mla
                | I3::Mls
                | I3::Mul
        );
        match op {
            I3::Pmul => size == 0,
            I3::Qdmulh | I3::Qrdmulh => size == 1 || size == 2,
            _ if no64 => size != 3,
            _ => size != 3 || q,
        }
    };
    if !ok {
        return false;
    }
    let n = if is_scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize
    };
    let mut r: u128 = 0;
    for k in 0..n {
        let x = int3(
            fpu,
            op,
            elem(a, k, esize),
            elem(b, k, esize),
            elem(d, k, esize),
            esize,
            u,
        );
        set_elem(&mut r, k, esize, x);
    }
    if is_scalar {
        set_scalar(st, rd, r as u64, esize);
    } else {
        set_vec(st, rd, r, q);
    }
    true
}

/// ADDP, SMAXP, SMINP, UMAXP, UMINP (vector).
fn pairwise3(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 11);
    if size == 3 && (opcode != 0b10111 || !q) {
        return false;
    }
    if opcode == 0b10111 && u {
        return false;
    }
    let esize = 8u32 << size;
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let (a, b) = (st.v[rn as usize], st.v[rm as usize]);
    let n = (if q { 128 } else { 64 }) / esize;
    let mut r = 0u128;
    for k in 0..n {
        let src = if k < n / 2 { a } else { b };
        let j = (k % (n / 2)) * 2;
        let (x, y) = (elem(src, j, esize), elem(src, j + 1, esize));
        let (sx, sy) = (int(x, esize, u), int(y, esize, u));
        let v = match opcode {
            0b10100 => sx.max(sy) as u64,
            0b10101 => sx.min(sy) as u64,
            _ => x.wrapping_add(y),
        };
        set_elem(&mut r, k, esize, v);
    }
    set_vec(st, rd, r, q);
    true
}

/// The floating-point operations of the three-same group.
fn fp3(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let hi = bit(i, 23);
    let sz = bit(i, 22);
    let opcode = bits(i, 15, 11);
    let p = fprec(sz);
    if !is_scalar && sz == 1 && !q {
        return false;
    }
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let (a, b, d) = (st.v[rn as usize], st.v[rm as usize], st.v[rd as usize]);
    let esize = p.bits();
    enum F {
        Bin(fn(&mut Fpu, Prec, u64, u64) -> u64),
        Fma(bool),
        Pair(fn(&mut Fpu, Prec, u64, u64) -> u64),
    }
    let max_nm = |f: &mut Fpu, p, x, y| f.max_min(p, x, y, true, true);
    let min_nm = |f: &mut Fpu, p, x, y| f.max_min(p, x, y, false, true);
    let max = |f: &mut Fpu, p, x, y| f.max_min(p, x, y, true, false);
    let min = |f: &mut Fpu, p, x, y| f.max_min(p, x, y, false, false);
    let add = |f: &mut Fpu, p, x, y| f.op(Op::Add, p, x, y);
    let sub = |f: &mut Fpu, p, x, y| f.op(Op::Sub, p, x, y);
    let mul = |f: &mut Fpu, p, x, y| f.op(Op::Mul, p, x, y);
    let div = |f: &mut Fpu, p, x, y| f.op(Op::Div, p, x, y);
    let mulx = |f: &mut Fpu, p, x, y| f.mulx(p, x, y);
    let recps = |f: &mut Fpu, p, x, y| f.recip_step(p, x, y);
    let rsqrts = |f: &mut Fpu, p, x, y| f.rsqrt_step(p, x, y);
    // (FPAbs clears the sign of a NaN too)
    let abd = |f: &mut Fpu, p: Prec, x, y| f.op(Op::Sub, p, x, y) & !p.sign();
    let cmeq = |f: &mut Fpu, p: Prec, x, y| {
        if f.cmp_mask(p, x, y, CmpKind::Eq, false) {
            p.mask()
        } else {
            0
        }
    };
    let cmge = |f: &mut Fpu, p: Prec, x, y| {
        if f.cmp_mask(p, x, y, CmpKind::Ge, false) {
            p.mask()
        } else {
            0
        }
    };
    let cmgt = |f: &mut Fpu, p: Prec, x, y| {
        if f.cmp_mask(p, x, y, CmpKind::Gt, false) {
            p.mask()
        } else {
            0
        }
    };
    let acge = |f: &mut Fpu, p: Prec, x, y| {
        if f.cmp_mask(p, x, y, CmpKind::Ge, true) {
            p.mask()
        } else {
            0
        }
    };
    let acgt = |f: &mut Fpu, p: Prec, x, y| {
        if f.cmp_mask(p, x, y, CmpKind::Gt, true) {
            p.mask()
        } else {
            0
        }
    };
    let f = match (u, opcode, hi) {
        (false, 0b11000, 0) => F::Bin(max_nm),
        (false, 0b11000, 1) => F::Bin(min_nm),
        (false, 0b11001, 0) => F::Fma(false),
        (false, 0b11001, 1) => F::Fma(true),
        (false, 0b11010, 0) => F::Bin(add),
        (false, 0b11010, 1) => F::Bin(sub),
        (false, 0b11011, 0) => F::Bin(mulx),
        (false, 0b11100, 0) => F::Bin(cmeq),
        (false, 0b11110, 0) => F::Bin(max),
        (false, 0b11110, 1) => F::Bin(min),
        (false, 0b11111, 0) => F::Bin(recps),
        (false, 0b11111, 1) => F::Bin(rsqrts),
        (true, 0b11000, 0) => F::Pair(max_nm),
        (true, 0b11000, 1) => F::Pair(min_nm),
        (true, 0b11010, 0) => F::Pair(add),
        (true, 0b11010, 1) => F::Bin(abd),
        (true, 0b11011, 0) => F::Bin(mul),
        (true, 0b11100, 0) => F::Bin(cmge),
        (true, 0b11100, 1) => F::Bin(cmgt),
        (true, 0b11101, 0) => F::Bin(acge),
        (true, 0b11101, 1) => F::Bin(acgt),
        (true, 0b11110, 0) => F::Pair(max),
        (true, 0b11110, 1) => F::Pair(min),
        (true, 0b11111, 0) => F::Bin(div),
        _ => return false,
    };
    if is_scalar {
        // the scalar forms: FMULX, FCMEQ, FRECPS, FRSQRTS, FABD, FCMGE, FCMGT, FACGE, FACGT
        let allowed = matches!(
            (u, opcode, hi),
            (false, 0b11011, 0)
                | (false, 0b11100, 0)
                | (false, 0b11111, _)
                | (true, 0b11010, 1)
                | (true, 0b11100, _)
                | (true, 0b11101, _)
        );
        if !allowed {
            return false;
        }
        let F::Bin(g) = f else { return false };
        let r = g(fpu, p, elem(a, 0, esize), elem(b, 0, esize));
        set_scalar(st, rd, r, esize);
        return true;
    }
    let n = (if q { 128 } else { 64 }) / esize;
    let mut r = 0u128;
    for k in 0..n {
        let v = match &f {
            F::Bin(g) => g(fpu, p, elem(a, k, esize), elem(b, k, esize)),
            F::Fma(neg) => {
                let x = elem(a, k, esize) ^ if *neg { p.sign() } else { 0 };
                fpu.mul_add(p, elem(d, k, esize), x, elem(b, k, esize))
            }
            F::Pair(g) => {
                let src = if k < n / 2 { a } else { b };
                let j = (k % (n / 2)) * 2;
                g(fpu, p, elem(src, j, esize), elem(src, j + 1, esize))
            }
        };
        set_elem(&mut r, k, esize, v);
    }
    set_vec(st, rd, r, q);
    true
}

/// The three-different group: long, wide and narrowing operations (vector), and SQDMLAL, SQDMLSL, SQDMULL.
fn three_diff(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 12);
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let (a, b, d) = (st.v[rn as usize], st.v[rm as usize], st.v[rd as usize]);
    let esize = 8u32 << size;
    let wide = esize * 2;
    if is_scalar {
        if u || !matches!(opcode, 0b1001 | 0b1011 | 0b1101) || !(size == 1 || size == 2) {
            return false;
        }
        let x = sext(elem(a, 0, esize), esize) as i128;
        let y = sext(elem(b, 0, esize), esize) as i128;
        let prod = sat(fpu, 2 * x * y, wide, false);
        let r = match opcode {
            0b1101 => prod,
            0b1001 => sat(
                fpu,
                sext(scalar(st, rd, wide), wide) as i128 + sext(prod, wide) as i128,
                wide,
                false,
            ),
            _ => sat(
                fpu,
                sext(scalar(st, rd, wide), wide) as i128 - sext(prod, wide) as i128,
                wide,
                false,
            ),
        };
        set_scalar(st, rd, r, wide);
        return true;
    }
    if size == 3 {
        return false;
    }
    let half = if q { 1 } else { 0 };
    let n = 64 / esize;
    let mut r = 0u128;
    match opcode {
        // ADDHN, SUBHN, RADDHN, RSUBHN: wide operands, narrow results into the low or high half
        0b0100 | 0b0110 => {
            let mut out = d;
            if !q {
                out = 0;
            }
            for k in 0..n {
                let (x, y) = (elem(a, k, wide), elem(b, k, wide));
                let mut v = if opcode == 0b0100 {
                    x.wrapping_add(y)
                } else {
                    x.wrapping_sub(y)
                } & mask(wide);
                if u {
                    v = v.wrapping_add(1 << (esize - 1)) & mask(wide);
                }
                set_elem(&mut out, k + half * n, esize, v >> esize);
            }
            st.v[rd as usize] = out;
            return true;
        }
        _ => {}
    }
    for k in 0..n {
        let x = elem(a, k + half * n, esize);
        let y = elem(b, k + half * n, esize);
        let (sx, sy) = (int(x, esize, u), int(y, esize, u));
        let acc = elem(d, k, wide);
        let v: u64 = match (opcode, u) {
            (0b0000, _) => (sx + sy) as u64,
            (0b0001, _) => (int(elem(a, k, wide), wide, u) + sy) as u64,
            (0b0010, _) => (sx - sy) as u64,
            (0b0011, _) => (int(elem(a, k, wide), wide, u) - sy) as u64,
            (0b0101, _) => acc.wrapping_add((sx - sy).unsigned_abs() as u64),
            (0b0111, _) => (sx - sy).unsigned_abs() as u64,
            (0b1000, _) => acc.wrapping_add((sx * sy) as u64),
            (0b1010, _) => acc.wrapping_sub((sx * sy) as u64),
            (0b1100, _) => (sx * sy) as u64,
            (0b1001, false) | (0b1011, false) | (0b1101, false) => {
                if !(size == 1 || size == 2) {
                    return false;
                }
                let prod = sat(fpu, 2 * sx * sy, wide, false);
                match opcode {
                    0b1101 => prod,
                    0b1001 => sat(
                        fpu,
                        sext(acc, wide) as i128 + sext(prod, wide) as i128,
                        wide,
                        false,
                    ),
                    _ => sat(
                        fpu,
                        sext(acc, wide) as i128 - sext(prod, wide) as i128,
                        wide,
                        false,
                    ),
                }
            }
            (0b1110, false) => {
                // PMULL (8 x 8 -> 16); the 64 x 64 form is the cryptographic extension's
                if size != 0 {
                    return false;
                }
                let mut p = 0u64;
                for j in 0..8 {
                    if y >> j & 1 != 0 {
                        p ^= x << j;
                    }
                }
                p
            }
            _ => return false,
        };
        set_elem(&mut r, k, wide, v & mask(wide));
    }
    st.v[rd as usize] = r;
    true
}

/// Integer two-register-misc operations on one element.
fn two_misc(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 16, 12);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let a = st.v[rn as usize];
    let d = st.v[rd as usize];
    let esize = 8u32 << size;
    // floating point (opcodes 01100.. with size 1x, and 1x1xx)
    let fp = (opcode >= 0b11000)
        || ((0b01100..=0b01111).contains(&opcode) && size >= 2)
        || opcode == 0b10110
        || opcode == 0b10111;
    if fp {
        return fp_misc(st, fpu, i, is_scalar);
    }
    let n = if is_scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize
    };
    let m = mask(esize);
    // the narrowing ones (XTN, SQXTN, UQXTN, SQXTUN) and the widening ones (SHLL)
    match (opcode, u) {
        (0b10010, false) | (0b10100, _) | (0b10010, true) => {
            if size == 3 {
                return false;
            }
            let wide = esize * 2;
            let half = if q && !is_scalar { 1 } else { 0 };
            let cnt = if is_scalar { 1 } else { 64 / esize };
            let mut out = if is_scalar || !q { 0 } else { d };
            for k in 0..cnt {
                let x = elem(a, k, wide);
                let v = match (opcode, u) {
                    (0b10010, false) => {
                        if is_scalar {
                            return false;
                        }
                        x & m
                    }
                    (0b10100, false) => sat(fpu, sext(x, wide) as i128, esize, false),
                    (0b10100, true) => sat(fpu, x as i128, esize, true),
                    _ => sat(fpu, sext(x, wide) as i128, esize, true),
                };
                set_elem(&mut out, k + half * cnt, esize, v);
            }
            st.v[rd as usize] = out;
            return true;
        }
        (0b10011, true) => {
            if is_scalar || size == 3 {
                return false;
            }
            let half = if q { 1 } else { 0 };
            let cnt = 64 / esize;
            let mut out = 0u128;
            for k in 0..cnt {
                set_elem(
                    &mut out,
                    k,
                    esize * 2,
                    elem(a, k + half * cnt, esize) << esize,
                );
            }
            st.v[rd as usize] = out;
            return true;
        }
        _ => {}
    }
    // the pairwise long ones: SADDLP, UADDLP, SADALP, UADALP
    if matches!(opcode, 0b00010 | 0b00110) {
        if is_scalar || size == 3 {
            return false;
        }
        let wide = esize * 2;
        let cnt = (if q { 128 } else { 64 }) / wide;
        let mut out = 0u128;
        for k in 0..cnt {
            let s = int(elem(a, 2 * k, esize), esize, u) + int(elem(a, 2 * k + 1, esize), esize, u);
            let acc = if opcode == 0b00110 {
                elem(d, k, wide)
            } else {
                0
            };
            set_elem(&mut out, k, wide, acc.wrapping_add(s as u64));
        }
        set_vec(st, rd, out, q);
        return true;
    }
    let ok = if is_scalar {
        match opcode {
            0b00011 | 0b00111 => true,
            0b01000 | 0b01001 | 0b01011 => size == 3,
            0b01010 => size == 3 && !u,
            _ => false,
        }
    } else {
        match (opcode, u) {
            (0b00000, false) => size != 3,
            (0b00000, true) => size < 2,
            (0b00001, false) => size == 0,
            (0b00100, _) => size != 3,
            (0b00101, _) => size == 0 || (u && size == 1),
            (0b00011 | 0b00111, _) | (0b01000 | 0b01001 | 0b01011, _) => size != 3 || q,
            (0b01010, false) => size != 3 || q,
            _ => false,
        }
    };
    if !ok {
        return false;
    }
    // CNT, NOT, RBIT: on bytes
    let (esize, n, m) = if opcode == 0b00101 && !is_scalar {
        (8, if q { 16 } else { 8 }, 0xff)
    } else {
        (esize, n, m)
    };
    let mut r = 0u128;
    // REV16, REV32, REV64: the elements of each container reversed
    if !is_scalar && matches!((opcode, u), (0b00000, _) | (0b00001, false)) {
        let container = match (opcode, u) {
            (0b00000, false) => 64,
            (0b00000, true) => 32,
            _ => 16,
        };
        let per = container / esize;
        for k in 0..(128 / esize) {
            let base = k - k % per;
            set_elem(&mut r, k, esize, elem(a, base + (per - 1 - k % per), esize));
        }
        set_vec(st, rd, r, q);
        return true;
    }
    for k in 0..n {
        let x = elem(a, k, esize);
        let sx = sext(x, esize) as i128;
        let v = match (opcode, u) {
            // SUQADD: the signed accumulator plus the unsigned source; USQADD: the unsigned accumulator plus the
            // signed source
            (0b00011, false) => sat(
                fpu,
                sext(elem(d, k, esize), esize) as i128 + x as i128,
                esize,
                false,
            ),
            (0b00011, true) => sat(fpu, elem(d, k, esize) as i128 + sx, esize, true),
            (0b00100, false) => cls(x, esize),
            (0b00100, true) => (x.leading_zeros() - (64 - esize)) as u64,
            (0b00101, false) => x.count_ones() as u64,
            (0b00101, true) => {
                if size == 0 {
                    !x & m
                } else {
                    (x as u8).reverse_bits() as u64
                }
            }
            (0b00111, false) => sat(fpu, sx.abs(), esize, false),
            (0b00111, true) => sat(fpu, -sx, esize, false),
            (0b01000, false) => {
                if sx > 0 {
                    m
                } else {
                    0
                }
            }
            (0b01000, true) => {
                if sx >= 0 {
                    m
                } else {
                    0
                }
            }
            (0b01001, false) => {
                if sx == 0 {
                    m
                } else {
                    0
                }
            }
            (0b01001, true) => {
                if sx <= 0 {
                    m
                } else {
                    0
                }
            }
            (0b01010, false) => {
                if sx < 0 {
                    m
                } else {
                    0
                }
            }
            (0b01011, false) => (sx.unsigned_abs() as u64) & m,
            (0b01011, true) => ((-sx) as u64) & m,
            _ => return false,
        };
        set_elem(&mut r, k, esize, v);
    }
    if is_scalar {
        set_scalar(st, rd, r as u64, esize);
    } else {
        set_vec(st, rd, r, q);
    }
    true
}

/// The floating-point operations of the two-register-misc group (vector and scalar).
fn fp_misc(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let hi = bit(i, 23);
    let sz = bit(i, 22);
    let opcode = bits(i, 16, 12);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let a = st.v[rn as usize];
    let d = st.v[rd as usize];
    // FCVTN, FCVTXN (narrowing) and FCVTL (widening)
    if opcode == 0b10110 || opcode == 0b10111 {
        if hi != 0 {
            return false;
        }
        let narrow = opcode == 0b10110;
        if is_scalar {
            // only FCVTXN has a scalar form
            if !(narrow && u && sz == 1) {
                return false;
            }
            let r = fpu.convert_odd(scalar(st, rn, 64));
            set_scalar(st, rd, r, 32);
            return true;
        }
        let (big, small) = if sz == 0 {
            (Prec::S, Prec::H)
        } else {
            (Prec::D, Prec::S)
        };
        if u && !(narrow && sz == 1) {
            return false;
        }
        let cnt = if big == Prec::S { 4 } else { 2 };
        if narrow {
            let half = if q { 1 } else { 0 };
            let mut out = if q { d } else { 0 };
            for k in 0..cnt {
                let x = elem(a, k, big.bits());
                let v = if u {
                    fpu.convert_odd(x)
                } else {
                    fpu.convert(big, small, x)
                };
                set_elem(&mut out, k + half * cnt, small.bits(), v);
            }
            st.v[rd as usize] = out;
        } else {
            let half = if q { 1 } else { 0 };
            let mut out = 0u128;
            for k in 0..cnt {
                let x = elem(a, k + half * cnt, small.bits());
                set_elem(&mut out, k, big.bits(), fpu.convert(small, big, x));
            }
            st.v[rd as usize] = out;
        }
        return true;
    }
    let p = fprec(sz);
    if !is_scalar && sz == 1 && !q {
        return false;
    }
    let esize = p.bits();
    let cur = fpu.rmode();
    let zero = 0u64;
    type G = Box<dyn Fn(&mut Fpu, u64) -> u64>;
    let g: G = match (u, opcode, hi) {
        (false, 0b11000, 0) => {
            Box::new(move |f: &mut Fpu, x| f.round_int(p, x, Rm::Nearest, false))
        }
        (false, 0b11000, 1) => {
            Box::new(move |f: &mut Fpu, x| f.round_int(p, x, Rm::PlusInf, false))
        }
        (false, 0b11001, 0) => {
            Box::new(move |f: &mut Fpu, x| f.round_int(p, x, Rm::MinusInf, false))
        }
        (false, 0b11001, 1) => Box::new(move |f: &mut Fpu, x| f.round_int(p, x, Rm::Zero, false)),
        (true, 0b11000, 0) => Box::new(move |f: &mut Fpu, x| f.round_int(p, x, Rm::Away, false)),
        (true, 0b11001, 0) => Box::new(move |f: &mut Fpu, x| f.round_int(p, x, cur, true)),
        (true, 0b11001, 1) => Box::new(move |f: &mut Fpu, x| f.round_int(p, x, cur, false)),
        (_, 0b11010, _) | (_, 0b11011, _) | (_, 0b11100, 0) => {
            let rm = match (opcode, hi) {
                (0b11010, 0) => Rm::Nearest,
                (0b11010, _) => Rm::PlusInf,
                (0b11011, 0) => Rm::MinusInf,
                (0b11011, _) => Rm::Zero,
                _ => Rm::Away,
            };
            Box::new(move |f: &mut Fpu, x| f.to_fixed(p, x, 0, esize, u, rm))
        }
        (false, 0b11100, 1) => {
            // URECPE (32-bit elements)
            if sz != 0 || is_scalar {
                return false;
            }
            Box::new(|_f: &mut Fpu, x: u64| {
                if x >> 31 == 0 {
                    0xffff_ffff
                } else {
                    (crate::fpu::recip_estimate((x >> 23) as u32 & 0x1ff) as u64) << 23
                }
            })
        }
        (true, 0b11100, 1) => {
            // URSQRTE
            if sz != 0 || is_scalar {
                return false;
            }
            Box::new(|_f: &mut Fpu, x: u64| {
                if x >> 30 == 0 {
                    0xffff_ffff
                } else {
                    (crate::fpu::rsqrt_estimate((x >> 23) as u32 & 0x1ff) as u64) << 23
                }
            })
        }
        (_, 0b11101, 0) => Box::new(move |f: &mut Fpu, x| f.from_fixed(p, x, 0, esize, u)),
        (false, 0b11101, 1) => Box::new(move |f: &mut Fpu, x| f.recip_estimate(p, x)),
        (true, 0b11101, 1) => Box::new(move |f: &mut Fpu, x| f.rsqrt_estimate(p, x)),
        (false, 0b01100, 1) => Box::new(move |f: &mut Fpu, x| {
            if f.cmp_mask(p, x, zero, CmpKind::Gt, false) {
                p.mask()
            } else {
                0
            }
        }),
        (false, 0b01101, 1) => Box::new(move |f: &mut Fpu, x| {
            if f.cmp_mask(p, x, zero, CmpKind::Eq, false) {
                p.mask()
            } else {
                0
            }
        }),
        (false, 0b01110, 1) => Box::new(move |f: &mut Fpu, x| {
            if f.cmp_mask(p, zero, x, CmpKind::Gt, false) {
                p.mask()
            } else {
                0
            }
        }),
        (true, 0b01100, 1) => Box::new(move |f: &mut Fpu, x| {
            if f.cmp_mask(p, x, zero, CmpKind::Ge, false) {
                p.mask()
            } else {
                0
            }
        }),
        (true, 0b01101, 1) => Box::new(move |f: &mut Fpu, x| {
            if f.cmp_mask(p, zero, x, CmpKind::Ge, false) {
                p.mask()
            } else {
                0
            }
        }),
        (false, 0b01111, 1) => {
            if is_scalar {
                return false;
            }
            Box::new(move |_f: &mut Fpu, x| x & !p.sign())
        }
        (true, 0b01111, 1) => {
            if is_scalar {
                return false;
            }
            Box::new(move |_f: &mut Fpu, x| x ^ p.sign())
        }
        (true, 0b11111, 1) => {
            if is_scalar {
                return false;
            }
            Box::new(move |f: &mut Fpu, x| f.sqrt(p, x))
        }
        (false, 0b11111, 1) => {
            // FRECPX: scalar only
            if !is_scalar {
                return false;
            }
            Box::new(move |f: &mut Fpu, x| f.recpx(p, x))
        }
        _ => return false,
    };
    // the vector-only roundings
    if is_scalar && (0b11000..0b11010).contains(&opcode) {
        return false;
    }
    if is_scalar && opcode == 0b11100 && hi == 1 {
        return false;
    }
    let n = if is_scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize
    };
    let mut r = 0u128;
    for k in 0..n {
        set_elem(&mut r, k, esize, g(fpu, elem(a, k, esize)));
    }
    if is_scalar {
        set_scalar(st, rd, r as u64, esize);
    } else {
        set_vec(st, rd, r, q);
    }
    true
}

/// Across lanes: ADDV, SADDLV, UADDLV, SMAXV, UMAXV, SMINV, UMINV, FMAXV, FMINV, FMAXNMV, FMINNMV.
fn across(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 16, 12);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let a = st.v[rn as usize];
    if matches!(opcode, 0b01100 | 0b01111) {
        // floating point: 4S only (the other sizes are half precision)
        if !u || !q || size & 1 != 0 {
            return false;
        }
        let (max, num) = (size >> 1 == 0, opcode == 0b01100);
        let f = |fpu: &mut Fpu, x, y| fpu.max_min(Prec::S, x, y, max, num);
        let l = f(fpu, elem(a, 0, 32), elem(a, 1, 32));
        let h = f(fpu, elem(a, 2, 32), elem(a, 3, 32));
        let r = f(fpu, l, h);
        set_scalar(st, rd, r, 32);
        return true;
    }
    if size == 3 || (size == 2 && !q) {
        return false;
    }
    let esize = 8u32 << size;
    let n = (if q { 128 } else { 64 }) / esize;
    let vals: Vec<i128> = (0..n).map(|k| int(elem(a, k, esize), esize, u)).collect();
    let (r, out_bits) = match (opcode, u) {
        (0b00011, _) => (vals.iter().sum::<i128>() as u64, esize * 2),
        (0b01010, _) => (*vals.iter().max().unwrap() as u64, esize),
        (0b11010, _) => (*vals.iter().min().unwrap() as u64, esize),
        (0b11011, false) => (vals.iter().sum::<i128>() as u64, esize),
        _ => return false,
    };
    set_scalar(st, rd, r & mask(out_bits), out_bits);
    true
}

/// Scalar pairwise: ADDP (D), FADDP, FMAXP, FMINP, FMAXNMP, FMINNMP (S, D).
fn scalar_pairwise(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 16, 12);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let a = st.v[rn as usize];
    if !u {
        if opcode != 0b11011 || size != 3 {
            return false;
        }
        set_scalar(st, rd, elem(a, 0, 64).wrapping_add(elem(a, 1, 64)), 64);
        return true;
    }
    let p = fprec(size & 1);
    let (x, y) = (elem(a, 0, p.bits()), elem(a, 1, p.bits()));
    let hi = size >> 1;
    let r = match (opcode, hi) {
        (0b01100, 0) => fpu.max_min(p, x, y, true, true),
        (0b01100, 1) => fpu.max_min(p, x, y, false, true),
        (0b01101, 0) => fpu.op(Op::Add, p, x, y),
        (0b01111, 0) => fpu.max_min(p, x, y, true, false),
        (0b01111, 1) => fpu.max_min(p, x, y, false, false),
        _ => return false,
    };
    set_scalar(st, rd, r, p.bits());
    true
}

/// AdvSIMDExpandImm.
pub(crate) fn expand_imm(op: u32, cmode: u32, imm8: u64) -> Option<u64> {
    let rep32 = |v: u64| v | (v << 32);
    let rep16 = |v: u64| v | (v << 16) | (v << 32) | (v << 48);
    Some(match cmode >> 1 {
        0 => rep32(imm8),
        1 => rep32(imm8 << 8),
        2 => rep32(imm8 << 16),
        3 => rep32(imm8 << 24),
        4 => rep16(imm8),
        5 => rep16(imm8 << 8),
        6 => {
            if cmode & 1 == 0 {
                rep32((imm8 << 8) | 0xff)
            } else {
                rep32((imm8 << 16) | 0xffff)
            }
        }
        _ => {
            if cmode & 1 == 0 {
                if op == 0 {
                    imm8 * 0x0101_0101_0101_0101
                } else {
                    let mut v = 0;
                    for k in 0..8 {
                        if imm8 >> k & 1 != 0 {
                            v |= 0xffu64 << (8 * k);
                        }
                    }
                    v
                }
            } else if op == 0 {
                rep32(crate::fp::expand_imm(Prec::S, imm8 as u32))
            } else {
                crate::fp::expand_imm(Prec::D, imm8 as u32)
            }
        }
    })
}

/// The modified immediates: MOVI, MVNI, ORR, BIC, FMOV (vector, immediate).
fn modified_imm(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let op = bit(i, 29);
    let cmode = bits(i, 15, 12);
    let o2 = bit(i, 11);
    let rd = bits(i, 4, 0);
    let imm8 = ((bits(i, 18, 16) << 5) | bits(i, 9, 5)) as u64;
    if o2 != 0 {
        return false;
    }
    if cmode == 0b1111 && op == 1 && !q {
        return false;
    }
    let Some(imm) = expand_imm(op, cmode, imm8) else {
        return false;
    };
    let imm128 = (imm as u128) | ((imm as u128) << 64);
    let d = st.v[rd as usize];
    // (cmode, op): ORR for cmode 0xx1 and 10x1 with op 0; BIC with op 1; MVNI for 0xx0, 10x0, 110x with op 1
    let r = match (cmode, op) {
        (c, 0) if c & 0b1001 == 0b0001 || c & 0b1101 == 0b1001 => d | imm128,
        (c, 1) if c & 0b1001 == 0b0001 || c & 0b1101 == 0b1001 => d & !imm128,
        (c, 1) if c & 0b1001 == 0b0000 || c & 0b1101 == 0b1000 || c & 0b1110 == 0b1100 => !imm128,
        _ => imm128,
    };
    set_vec(st, rd, r, q);
    true
}

/// Shifts by an immediate (vector and scalar).
fn shift_imm(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0 || is_scalar;
    let u = bit(i, 29) != 0;
    let immh = bits(i, 22, 19);
    let immhb = bits(i, 22, 16);
    let opcode = bits(i, 15, 11);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let a = st.v[rn as usize];
    let d = st.v[rd as usize];
    let esize = match immh {
        1 => 8,
        2..=3 => 16,
        4..=7 => 32,
        _ => 64,
    };
    let right = 2 * esize - immhb;
    let left = immhb - esize;
    let narrow = matches!(opcode, 0b10000..=0b10011);
    let long = opcode == 0b10100;
    if (narrow || long) && esize == 64 {
        return false;
    }
    if !narrow && !long && esize == 64 && !q {
        return false;
    }
    if is_scalar
        && !narrow
        && esize != 64
        && !matches!(opcode, 0b01110 | 0b01100 | 0b11100 | 0b11111)
    {
        return false;
    }
    if is_scalar && long {
        return false;
    }
    // fixed point conversions
    if opcode == 0b11100 || opcode == 0b11111 {
        if esize < 32 {
            return false;
        }
        let p = if esize == 32 { Prec::S } else { Prec::D };
        let fbits = right;
        let n = if is_scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let mut r = 0u128;
        for k in 0..n {
            let x = elem(a, k, esize);
            let v = if opcode == 0b11100 {
                fpu.from_fixed(p, x, fbits, esize, u)
            } else {
                fpu.to_fixed(p, x, fbits, esize, u, Rm::Zero)
            };
            set_elem(&mut r, k, esize, v);
        }
        if is_scalar {
            set_scalar(st, rd, r as u64, esize);
        } else {
            set_vec(st, rd, r, q);
        }
        return true;
    }
    let m = mask(esize);
    if narrow {
        // SHRN, RSHRN, SQSHRN, SQRSHRN, UQSHRN, UQRSHRN, SQSHRUN, SQRSHRUN
        let wide = esize * 2;
        let half = if bit(i, 30) != 0 && !is_scalar { 1 } else { 0 };
        let cnt = if is_scalar { 1 } else { 64 / esize };
        let round = opcode & 1 != 0;
        let mut out = if is_scalar || bit(i, 30) == 0 { 0 } else { d };
        let shift = right;
        for k in 0..cnt {
            let x = elem(a, k, wide);
            // SHRN, RSHRN, UQSHRN, UQRSHRN read the wide elements unsigned; the others signed
            let signed_src = !matches!(
                (opcode, u),
                (0b10000 | 0b10001, false) | (0b10010 | 0b10011, true)
            );
            let v = if signed_src {
                sext(x, wide) as i128
            } else {
                x as i128
            };
            let rnd = if round { 1i128 << (shift - 1) } else { 0 };
            let sh = (v + rnd) >> shift;
            let r = match (opcode, u) {
                (0b10000 | 0b10001, false) => {
                    if is_scalar {
                        return false;
                    }
                    (sh as u64) & m
                }
                (0b10010 | 0b10011, false) => sat(fpu, sh, esize, false),
                (0b10010 | 0b10011, true) => sat(fpu, sh, esize, true),
                (0b10000 | 0b10001, true) => sat(fpu, sh, esize, true),
                _ => return false,
            };
            set_elem(&mut out, k + half * cnt, esize, r);
        }
        st.v[rd as usize] = out;
        return true;
    }
    if long {
        // SSHLL, USHLL (SXTL, UXTL)
        let half = if bit(i, 30) != 0 { 1 } else { 0 };
        let cnt = 64 / esize;
        let mut out = 0u128;
        for k in 0..cnt {
            let x = int(elem(a, k + half * cnt, esize), esize, u);
            set_elem(&mut out, k, esize * 2, (x << left) as u64);
        }
        st.v[rd as usize] = out;
        return true;
    }
    let n = if is_scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize
    };
    let mut r = 0u128;
    for k in 0..n {
        let x = elem(a, k, esize);
        let acc = elem(d, k, esize);
        let v = int(x, esize, u);
        let shr = |round: bool| -> u64 {
            let rnd = if round { 1i128 << (right - 1) } else { 0 };
            (((v + rnd) >> right) as u64) & m
        };
        let out = match (opcode, u) {
            (0b00000, _) => shr(false),
            (0b00010, _) => acc.wrapping_add(shr(false)) & m,
            (0b00100, _) => shr(true),
            (0b00110, _) => acc.wrapping_add(shr(true)) & m,
            (0b01010, false) => (x << left) & m,
            (0b01000, true) => {
                // SRI: shift right and insert
                let keep = if right >= 64 { m } else { !(m >> right) & m };
                (acc & keep) | ((x >> right.min(63)) * (right < 64) as u64)
            }
            (0b01010, true) => {
                // SLI
                let keep = !(m << left) & m;
                (acc & keep) | ((x << left) & m)
            }
            (0b01110, _) => sat(fpu, v << left, esize, u),
            (0b01100, true) => sat(fpu, sext(x, esize) as i128 * (1i128 << left), esize, true),
            _ => return false,
        };
        set_elem(&mut r, k, esize, out);
    }
    if is_scalar {
        set_scalar(st, rd, r as u64, esize);
    } else {
        set_vec(st, rd, r, q);
    }
    true
}

/// Copy: DUP (element, general), SMOV, UMOV, INS (general, element).
fn copy(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let op = bit(i, 29);
    let imm5 = bits(i, 20, 16);
    let imm4 = bits(i, 14, 11);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    if imm5 & 0xf == 0 {
        return false;
    }
    let size = imm5.trailing_zeros();
    let esize = 8u32 << size;
    let idx = imm5 >> (size + 1);
    if op == 1 {
        // INS (element)
        if !q {
            return false;
        }
        let src = imm4 >> size;
        let v = elem(st.v[rn as usize], src, esize);
        let mut d = st.v[rd as usize];
        set_elem(&mut d, idx, esize, v);
        st.v[rd as usize] = d;
        return true;
    }
    match imm4 {
        0b0000 => {
            if esize == 64 && !q {
                return false;
            }
            let v = elem(st.v[rn as usize], idx, esize);
            let mut r = 0u128;
            for k in 0..(128 / esize) {
                set_elem(&mut r, k, esize, v);
            }
            set_vec(st, rd, r, q);
        }
        0b0001 => {
            if esize == 64 && !q {
                return false;
            }
            let v = crate::fp::xreg(st, rn);
            let mut r = 0u128;
            for k in 0..(128 / esize) {
                set_elem(&mut r, k, esize, v);
            }
            set_vec(st, rd, r, q);
        }
        0b0011 => {
            if !q {
                return false;
            }
            let v = crate::fp::xreg(st, rn);
            let mut d = st.v[rd as usize];
            set_elem(&mut d, idx, esize, v);
            st.v[rd as usize] = d;
        }
        0b0101 | 0b0111 => {
            let signed = imm4 == 0b0101;
            // SMOV: to W (Q 0) from B, H; to X (Q 1) from B, H, S. UMOV: W from B, H, S (Q 0); X from D (Q 1)
            let ok = if signed {
                (q && esize <= 32) || (!q && esize <= 16)
            } else {
                (q && esize == 64) || (!q && esize <= 32)
            };
            if !ok {
                return false;
            }
            let v = elem(st.v[rn as usize], idx, esize);
            let r = if signed {
                let s = sext(v, esize) as u64;
                if q { s } else { s & 0xffff_ffff }
            } else {
                v
            };
            crate::fp::set_xreg(st, rd, r);
        }
        _ => return false,
    }
    true
}

/// UZP1, UZP2, TRN1, TRN2, ZIP1, ZIP2.
fn permute(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 14, 12);
    if size == 3 && !q {
        return false;
    }
    let esize = 8u32 << size;
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let (a, b) = (st.v[rn as usize], st.v[rm as usize]);
    let n = (if q { 128 } else { 64 }) / esize;
    let part = opcode >> 2;
    let mut r = 0u128;
    for k in 0..n {
        let v = match opcode & 3 {
            // UZP: the even (or odd) elements of a then b
            1 => {
                let j = 2 * k + part;
                if j < n {
                    elem(a, j, esize)
                } else {
                    elem(b, j - n, esize)
                }
            }
            // TRN
            2 => {
                let j = (k & !1) + part;
                if k & 1 == 0 {
                    elem(a, j, esize)
                } else {
                    elem(b, j, esize)
                }
            }
            // ZIP
            3 => {
                let base = part * n / 2;
                let j = base + k / 2;
                if k & 1 == 0 {
                    elem(a, j, esize)
                } else {
                    elem(b, j, esize)
                }
            }
            _ => return false,
        };
        set_elem(&mut r, k, esize, v);
    }
    set_vec(st, rd, r, q);
    true
}

/// EXT.
fn extract(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    let imm4 = bits(i, 14, 11);
    if bits(i, 23, 22) != 0 || (!q && imm4 >= 8) {
        return false;
    }
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let bytes = if q { 16 } else { 8 };
    let mut src = [0u8; 32];
    src[..16].copy_from_slice(&st.v[rn as usize].to_le_bytes());
    let lo = src[..bytes].to_vec();
    let hi = st.v[rm as usize].to_le_bytes();
    let mut cat = lo;
    cat.extend_from_slice(&hi[..bytes]);
    let mut out = [0u8; 16];
    out[..bytes].copy_from_slice(&cat[imm4 as usize..imm4 as usize + bytes]);
    set_vec(st, rd, u128::from_le_bytes(out), q);
    true
}

/// TBL, TBX.
fn table(st: &mut ArchState, i: u32) -> bool {
    let q = bit(i, 30) != 0;
    if bits(i, 23, 22) != 0 {
        return false;
    }
    let len = bits(i, 14, 13) + 1;
    let tbx = bit(i, 12) != 0;
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let mut tbl = Vec::with_capacity(64);
    for k in 0..len {
        tbl.extend_from_slice(&st.v[((rn + k) % 32) as usize].to_le_bytes());
    }
    let idx = st.v[rm as usize].to_le_bytes();
    let d = st.v[rd as usize].to_le_bytes();
    let mut out = [0u8; 16];
    let bytes = if q { 16 } else { 8 };
    for k in 0..bytes {
        let j = idx[k] as usize;
        out[k] = if j < tbl.len() {
            tbl[j]
        } else if tbx {
            d[k]
        } else {
            0
        };
    }
    set_vec(st, rd, u128::from_le_bytes(out), q);
    true
}

/// Operations by element (vector and scalar).
fn by_element(st: &mut ArchState, fpu: &mut Fpu, i: u32, is_scalar: bool) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let (l, m, h) = (bit(i, 21), bit(i, 20), bit(i, 11));
    let opcode = bits(i, 15, 12);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let fp = matches!(
        (u, opcode),
        (false, 0b0001) | (false, 0b0101) | (false, 0b1001) | (true, 0b1001)
    );
    let a = st.v[rn as usize];
    let d = st.v[rd as usize];
    if fp {
        if size < 2 {
            return false;
        }
        let sz = size & 1;
        let p = fprec(sz);
        if sz == 1 && (l != 0 || (!q && !is_scalar)) {
            return false;
        }
        let idx = if sz == 1 { h } else { (h << 1) | l };
        let rm = (m << 4) | bits(i, 19, 16);
        let e = elem(st.v[rm as usize], idx, p.bits());
        let esize = p.bits();
        let n = if is_scalar {
            1
        } else {
            (if q { 128 } else { 64 }) / esize
        };
        let mut r = 0u128;
        for k in 0..n {
            let x = elem(a, k, esize);
            let v = match (u, opcode) {
                (false, 0b0001) => fpu.mul_add(p, elem(d, k, esize), x, e),
                (false, 0b0101) => fpu.mul_add(p, elem(d, k, esize), x ^ p.sign(), e),
                (false, 0b1001) => fpu.op(Op::Mul, p, x, e),
                _ => fpu.mulx(p, x, e),
            };
            set_elem(&mut r, k, esize, v);
        }
        if is_scalar {
            set_scalar(st, rd, r as u64, esize);
        } else {
            set_vec(st, rd, r, q);
        }
        return true;
    }
    // integer: H (index H:L:M, Rm 0..15) or S (index H:L, Rm 0..31)
    let (idx, rm) = match size {
        1 => ((h << 2) | (l << 1) | m, bits(i, 19, 16)),
        2 => ((h << 1) | l, (m << 4) | bits(i, 19, 16)),
        _ => return false,
    };
    let esize = 8u32 << size;
    let e = elem(st.v[rm as usize], idx, esize);
    let long = matches!(opcode, 0b0010 | 0b0011 | 0b0110 | 0b0111 | 0b1010 | 0b1011);
    if is_scalar {
        let wide = esize * 2;
        let x = sext(elem(a, 0, esize), esize) as i128;
        let y = sext(e, esize) as i128;
        let r = match (u, opcode) {
            (false, 0b1100) | (false, 0b1101) => {
                let rnd = if opcode == 0b1101 {
                    1i128 << (esize - 1)
                } else {
                    0
                };
                let v = sat(fpu, (2 * x * y + rnd) >> esize, esize, false);
                set_scalar(st, rd, v, esize);
                return true;
            }
            (false, 0b1011) => sat(fpu, 2 * x * y, wide, false),
            (false, 0b0011) | (false, 0b0111) => {
                let prod = sat(fpu, 2 * x * y, wide, false);
                let acc = sext(scalar(st, rd, wide), wide) as i128;
                let s = if opcode == 0b0011 {
                    acc + sext(prod, wide) as i128
                } else {
                    acc - sext(prod, wide) as i128
                };
                sat(fpu, s, wide, false)
            }
            _ => return false,
        };
        set_scalar(st, rd, r, wide);
        return true;
    }
    if long {
        let wide = esize * 2;
        let half = if q { 1 } else { 0 };
        let cnt = 64 / esize;
        let mut r = 0u128;
        for k in 0..cnt {
            let x = int(elem(a, k + half * cnt, esize), esize, u);
            let y = int(e, esize, u);
            let acc = elem(d, k, wide);
            let v = match (u, opcode) {
                (_, 0b0010) => acc.wrapping_add((x * y) as u64),
                (_, 0b0110) => acc.wrapping_sub((x * y) as u64),
                (_, 0b1010) => (x * y) as u64,
                (false, 0b0011) | (false, 0b0111) | (false, 0b1011) => {
                    let prod = sat(fpu, 2 * x * y, wide, false);
                    match opcode {
                        0b1011 => prod,
                        0b0011 => sat(
                            fpu,
                            sext(acc, wide) as i128 + sext(prod, wide) as i128,
                            wide,
                            false,
                        ),
                        _ => sat(
                            fpu,
                            sext(acc, wide) as i128 - sext(prod, wide) as i128,
                            wide,
                            false,
                        ),
                    }
                }
                _ => return false,
            };
            set_elem(&mut r, k, wide, v & mask(wide));
        }
        st.v[rd as usize] = r;
        return true;
    }
    let n = (if q { 128 } else { 64 }) / esize;
    let mut r = 0u128;
    for k in 0..n {
        let x = elem(a, k, esize);
        let acc = elem(d, k, esize);
        let v = match (u, opcode) {
            (false, 0b1000) => x.wrapping_mul(e) & mask(esize),
            (true, 0b0000) => acc.wrapping_add(x.wrapping_mul(e)) & mask(esize),
            (true, 0b0100) => acc.wrapping_sub(x.wrapping_mul(e)) & mask(esize),
            (false, 0b1100) | (false, 0b1101) => {
                let (sx, sy) = (sext(x, esize) as i128, sext(e, esize) as i128);
                let rnd = if opcode == 0b1101 {
                    1i128 << (esize - 1)
                } else {
                    0
                };
                sat(fpu, (2 * sx * sy + rnd) >> esize, esize, false)
            }
            _ => return false,
        };
        set_elem(&mut r, k, esize, v);
    }
    set_vec(st, rd, r, q);
    true
}

/// The loads and stores of structures: LD1..LD4, ST1..ST4 (multiple structures, single structures, replicating).
/// `Ok(false)`: undefined.
pub fn structures<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
) -> Result<bool, Exception> {
    let q = bit(i, 30) != 0;
    let l = bit(i, 22) != 0;
    let post = bit(i, 23) != 0;
    let single = bit(i, 24) != 0;
    let (rt, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    let opcode = bits(i, 15, 12);
    let size = bits(i, 11, 10);
    if !post && rm != 0 {
        return Ok(false);
    }
    let base = crate::fp::base(st, rn)?;
    let mut addr = base;

    let total = if !single {
        if bit(i, 21) != 0 {
            return Ok(false);
        }
        // (registers, elements of a structure)
        let (rpt, selem) = match opcode {
            0b0000 => (1, 4),
            0b0010 => (4, 1),
            0b0100 => (1, 3),
            0b0110 => (3, 1),
            0b0111 => (1, 1),
            0b1000 => (1, 2),
            0b1010 => (2, 1),
            _ => return Ok(false),
        };
        if size == 3 && !q && selem != 1 {
            return Ok(false);
        }
        let esize = 8u32 << size;
        let ebytes = esize / 8;
        let elements = (if q { 128 } else { 64 }) / esize;
        let mut regs: Vec<u128> = (0..4).map(|k| st.v[((rt + k) % 32) as usize]).collect();
        for r in 0..rpt {
            for e in 0..elements {
                for s in 0..selem {
                    let t = ((r + s) % 32) as usize;
                    if l {
                        let v = crate::fp::read(st, mem, addr, ebytes)? as u64;
                        set_elem(&mut regs[t], e, esize, v);
                    } else {
                        let v = elem(regs[t], e, esize);
                        crate::fp::write(st, mem, addr, ebytes, v as u128)?;
                    }
                    addr = addr.wrapping_add(ebytes as u64);
                }
            }
        }
        if l {
            for k in 0..(rpt * selem).max(selem) {
                let t = ((rt + k) % 32) as usize;
                st.v[t] = if q {
                    regs[k as usize]
                } else {
                    regs[k as usize] & u64::MAX as u128
                };
            }
        }
        addr.wrapping_sub(base)
    } else {
        let r = bit(i, 21);
        let selem = (((opcode >> 1) & 1) << 1 | r) + 1;
        let s = bit(i, 12);
        let scale0 = opcode >> 2;
        let (scale, index, replicate) = match scale0 {
            0 => (0, (bit(i, 30) << 3) | (s << 2) | size, false),
            1 => {
                if size & 1 != 0 {
                    return Ok(false);
                }
                (1, (bit(i, 30) << 2) | (s << 1) | (size >> 1), false)
            }
            2 => {
                if size >= 2 {
                    return Ok(false);
                }
                if size == 0 {
                    (2, (bit(i, 30) << 1) | s, false)
                } else {
                    if s != 0 {
                        return Ok(false);
                    }
                    (3, bit(i, 30), false)
                }
            }
            _ => {
                if !l || s != 0 {
                    return Ok(false);
                }
                (size, 0, true)
            }
        };
        let esize = 8u32 << scale;
        let ebytes = esize / 8;
        let mut regs: Vec<u128> = (0..4).map(|k| st.v[((rt + k) % 32) as usize]).collect();
        for k in 0..selem {
            let t = k as usize;
            if replicate {
                let v = crate::fp::read(st, mem, addr, ebytes)? as u64;
                let mut x = 0u128;
                for e in 0..(128 / esize) {
                    set_elem(&mut x, e, esize, v);
                }
                regs[t] = if q { x } else { x & u64::MAX as u128 };
            } else if l {
                let v = crate::fp::read(st, mem, addr, ebytes)? as u64;
                set_elem(&mut regs[t], index, esize, v);
            } else {
                crate::fp::write(st, mem, addr, ebytes, elem(regs[t], index, esize) as u128)?;
            }
            addr = addr.wrapping_add(ebytes as u64);
        }
        if l {
            for k in 0..selem {
                st.v[((rt + k) % 32) as usize] = regs[k as usize];
            }
        }
        addr.wrapping_sub(base)
    };
    if post {
        let off = if rm == 31 {
            total
        } else {
            crate::fp::xreg(st, rm)
        };
        crate::fp::set_base(st, rn, base.wrapping_add(off));
    }
    Ok(true)
}
