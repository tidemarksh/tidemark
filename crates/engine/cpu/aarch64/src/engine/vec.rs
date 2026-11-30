//! Advanced SIMD data processing that translated code computes itself, in wasm's SIMD instructions, instead of
//! calling the runtime (`rt_fp`), which runs the reference meaning ([`crate::simd`]) on the state. Each form gives
//! what the reference gives, bit for bit (`tests/a64_simd.rs` runs both on random registers). Only the forms that
//! touch neither FPCR nor FPSR are here: integer and bitwise operations, shifts, moves of elements, immediates;
//! not the saturating ones (they set FPSR.QC) and no floating-point arithmetic.
//!
//! (Measured on a Debian boot on AArch64: of its processors' busy time, about 60% was the reference meaning of
//! floating-point and SIMD instructions, called one at a time from translated code (7% was translated code itself).
//! The loads and stores of SIMD registers took most of it, then shifts by an immediate, the three-same group and
//! EXT.)

use wasm_encoder::Instruction as W;

use crate::fp::{bit, bits};

/// The instruction's operands: `load(out, r)` pushes register `r` (a v128).
pub type Load<'a> = &'a mut dyn FnMut(&mut Vec<W<'static>>, u32);

/// The Advanced SIMD vector data-processing instruction `i`: its result pushed (a v128: for a 64-bit form, the high
/// half zero), and the register it goes to. `tmp`: a v128 local the code may use. None: not computed here (nothing
/// is pushed).
pub fn data(i: u32, load: Load, tmp: u32) -> Option<(Vec<W<'static>>, u32)> {
    let mut out = Vec::new();
    let rd = bits(i, 4, 0);
    // ADDP (scalar): 01 0 11110 11 11000 11011 10 Rn Rd
    if i & 0xffff_fc00 == 0x5ef1_b800 {
        load(&mut out, bits(i, 9, 5));
        out.push(W::V128Const(0));
        let swap: [u8; 16] = std::array::from_fn(|j| ((j + 8) % 16) as u8);
        out.push(W::I8x16Shuffle(swap));
        load(&mut out, bits(i, 9, 5));
        out.push(W::I64x2Add);
        low_half(&mut out);
        return Some((out, rd));
    }
    // DUP (element), scalar (MOV Dd, Vn.D[1] ...): 01 0 11110000 imm5 0 0000 1 Rn Rd: the element, the rest zero
    if i & 0xffe0_fc00 == 0x5e00_0400 {
        let imm5 = bits(i, 20, 16);
        if imm5 & 0xf == 0 {
            return None;
        }
        let size = imm5.trailing_zeros() as usize;
        let bytes = 1usize << size;
        let idx = (imm5 >> (size + 1)) as usize;
        let lanes: [u8; 16] = std::array::from_fn(|j| if j < bytes { (idx * bytes + j) as u8 } else { 16 });
        load(&mut out, bits(i, 9, 5));
        out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
        return Some((out, rd));
    }
    // ADD, SUB (scalar, 64-bit): 01 U 11110 11 1 Rm 10000 1 Rn Rd
    if i & 0xdfe0_fc00 == 0x5ee0_8400 {
        load(&mut out, bits(i, 9, 5));
        load(&mut out, bits(i, 20, 16));
        out.push(if bit(i, 29) == 0 { W::I64x2Add } else { W::I64x2Sub });
        low_half(&mut out);
        return Some((out, rd));
    }
    // vector forms only: 0 Q U 0111 0 / 0 Q U 01111 0 (the other scalar ones are left to the reference)
    if bit(i, 31) != 0 || bit(i, 28) != 0 {
        return None;
    }
    let b2924 = bits(i, 29, 24);
    let ok = if bits(i, 28, 24) == 0b01110 {
        if bits(i, 23, 21) == 0b000 && bit(i, 15) == 0 && bit(i, 10) == 1 {
            // copy: DUP (element), INS (element); the forms with a general register are the emitter's
            copy(i, load, &mut out)
        } else if b2924 == 0b001110 && bit(i, 21) == 0 && bit(i, 15) == 0 {
            match bits(i, 11, 10) {
                0b00 => table(i, load, &mut out),
                0b10 => permute(i, load, &mut out),
                _ => false,
            }
        } else if b2924 == 0b101110 && bit(i, 21) == 0 && bit(i, 15) == 0 && bit(i, 10) == 0 {
            extract(i, load, &mut out)
        } else if bit(i, 21) == 1 && bits(i, 20, 17) == 0 && bits(i, 11, 10) == 0b10 {
            two_misc(i, load, &mut out)
        } else if bit(i, 21) == 1 && bits(i, 20, 17) == 0b1000 && bits(i, 11, 10) == 0b10 {
            across(i, load, &mut out, tmp)
        } else if bit(i, 21) == 1 && bit(i, 10) == 1 && matches!(bits(i, 15, 11), 0b10100 | 0b10101 | 0b10111) {
            pairwise(i, load, &mut out)
        } else if bit(i, 21) == 1 && bit(i, 10) == 1 {
            three_same(i, load, &mut out)
        } else if bit(i, 21) == 1 && bits(i, 11, 10) == 0 {
            three_diff(i, load, &mut out)
        } else {
            false
        }
    } else if bits(i, 28, 23) == 0b011110 && bit(i, 10) == 1 {
        if bits(i, 22, 19) == 0 {
            modified_imm(i, load, &mut out)
        } else {
            shift_imm(i, load, &mut out)
        }
    } else {
        false
    };
    ok.then_some((out, rd))
}

fn splat64(v: u64) -> W<'static> {
    W::V128Const(((v as u128) | (v as u128) << 64) as i128)
}

/// The high 64 bits zeroed (a result of a 64-bit form).
fn low_half(out: &mut Vec<W<'static>>) {
    out.extend([W::V128Const(u64::MAX as i128), W::V128And]);
}

fn finish(out: &mut Vec<W<'static>>, q: bool) {
    if !q {
        low_half(out);
    }
}

/// The three-same group (vector): the bitwise operations, ADD, SUB, MUL, the comparisons, the maxima and minima,
/// URHADD.
fn three_same(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 11);
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    if opcode == 0b00011 {
        // AND, BIC, ORR, ORN, EOR, BSL, BIT, BIF
        match (u, size) {
            (false, 0) => {
                load(out, rn);
                load(out, rm);
                out.push(W::V128And);
            }
            (false, 1) => {
                load(out, rn);
                load(out, rm);
                out.push(W::V128AndNot);
            }
            (false, 2) => {
                load(out, rn);
                load(out, rm);
                out.push(W::V128Or);
            }
            (false, _) => {
                load(out, rn);
                load(out, rm);
                out.extend([W::V128Not, W::V128Or]);
            }
            (true, 0) => {
                load(out, rn);
                load(out, rm);
                out.push(W::V128Xor);
            }
            // bitselect(x, y, c) = (x & c) | (y & !c)
            (true, 1) => {
                // BSL: (d & a) | (!d & b)
                load(out, rn);
                load(out, rm);
                load(out, rd);
                out.push(W::V128Bitselect);
            }
            (true, 2) => {
                // BIT: (d & !b) | (a & b)
                load(out, rn);
                load(out, rd);
                load(out, rm);
                out.push(W::V128Bitselect);
            }
            (true, _) => {
                // BIF: (d & b) | (a & !b)
                load(out, rd);
                load(out, rn);
                load(out, rm);
                out.push(W::V128Bitselect);
            }
        }
        finish(out, q);
        return true;
    }
    // (the element sizes each operation has, as the reference: size 3 only with Q, and not at all for some)
    if size == 3 && !q {
        return false;
    }
    let w = match (opcode, u, size) {
        (0b10000, false, 0) => W::I8x16Add,
        (0b10000, false, 1) => W::I16x8Add,
        (0b10000, false, 2) => W::I32x4Add,
        (0b10000, false, _) => W::I64x2Add,
        (0b10000, true, 0) => W::I8x16Sub,
        (0b10000, true, 1) => W::I16x8Sub,
        (0b10000, true, 2) => W::I32x4Sub,
        (0b10000, true, _) => W::I64x2Sub,
        (0b10011, false, 1) => W::I16x8Mul,
        (0b10011, false, 2) => W::I32x4Mul,
        // MLA, MLS: d plus or minus the product
        (0b10010, _, 1 | 2) => {
            load(out, rd);
            load(out, rn);
            load(out, rm);
            out.push(if size == 1 { W::I16x8Mul } else { W::I32x4Mul });
            out.push(match (u, size) {
                (false, 1) => W::I16x8Add,
                (false, _) => W::I32x4Add,
                (true, 1) => W::I16x8Sub,
                (true, _) => W::I32x4Sub,
            });
            finish(out, q);
            return true;
        }
        // CMEQ
        (0b10001, true, 0) => W::I8x16Eq,
        (0b10001, true, 1) => W::I16x8Eq,
        (0b10001, true, 2) => W::I32x4Eq,
        (0b10001, true, _) => W::I64x2Eq,
        // CMGT, CMHI
        (0b00110, false, 0) => W::I8x16GtS,
        (0b00110, false, 1) => W::I16x8GtS,
        (0b00110, false, 2) => W::I32x4GtS,
        (0b00110, false, _) => W::I64x2GtS,
        (0b00110, true, 0) => W::I8x16GtU,
        (0b00110, true, 1) => W::I16x8GtU,
        (0b00110, true, 2) => W::I32x4GtU,
        // CMGE, CMHS
        (0b00111, false, 0) => W::I8x16GeS,
        (0b00111, false, 1) => W::I16x8GeS,
        (0b00111, false, 2) => W::I32x4GeS,
        (0b00111, false, _) => W::I64x2GeS,
        (0b00111, true, 0) => W::I8x16GeU,
        (0b00111, true, 1) => W::I16x8GeU,
        (0b00111, true, 2) => W::I32x4GeU,
        // SMAX, UMAX, SMIN, UMIN
        (0b01100, false, 0) => W::I8x16MaxS,
        (0b01100, false, 1) => W::I16x8MaxS,
        (0b01100, false, 2) => W::I32x4MaxS,
        (0b01100, true, 0) => W::I8x16MaxU,
        (0b01100, true, 1) => W::I16x8MaxU,
        (0b01100, true, 2) => W::I32x4MaxU,
        (0b01101, false, 0) => W::I8x16MinS,
        (0b01101, false, 1) => W::I16x8MinS,
        (0b01101, false, 2) => W::I32x4MinS,
        (0b01101, true, 0) => W::I8x16MinU,
        (0b01101, true, 1) => W::I16x8MinU,
        (0b01101, true, 2) => W::I32x4MinU,
        // URHADD
        (0b00010, true, 0) => W::I8x16AvgrU,
        (0b00010, true, 1) => W::I16x8AvgrU,
        // CMTST: (a & b) != 0
        (0b10001, false, _) => {
            load(out, rn);
            load(out, rm);
            out.extend([
                W::V128And,
                W::V128Const(0),
                match size {
                    0 => W::I8x16Ne,
                    1 => W::I16x8Ne,
                    2 => W::I32x4Ne,
                    _ => W::I64x2Ne,
                },
            ]);
            finish(out, q);
            return true;
        }
        _ => return false,
    };
    load(out, rn);
    load(out, rm);
    out.push(w);
    finish(out, q);
    true
}

/// Shifts by an immediate (vector): SSHR, USHR, SSRA, USRA, SHL, SRI, SLI, SHRN, SSHLL, USHLL.
fn shift_imm(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let immh = bits(i, 22, 19);
    let immhb = bits(i, 22, 16);
    let opcode = bits(i, 15, 11);
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let esize = match immh {
        1 => 8,
        2..=3 => 16,
        4..=7 => 32,
        _ => 64,
    };
    let right = 2 * esize - immhb;
    let left = immhb - esize;
    let k = esize.trailing_zeros() - 3;
    let (shl, shr_s, shr_u, add) = [
        (W::I8x16Shl, W::I8x16ShrS, W::I8x16ShrU, W::I8x16Add),
        (W::I16x8Shl, W::I16x8ShrS, W::I16x8ShrU, W::I16x8Add),
        (W::I32x4Shl, W::I32x4ShrS, W::I32x4ShrU, W::I32x4Add),
        (W::I64x2Shl, W::I64x2ShrS, W::I64x2ShrU, W::I64x2Add),
    ][k as usize]
    .clone();
    // `x` shifted right by `right` (1..=esize), signed or not: wasm takes the count modulo the lane's size
    let shr = |out: &mut Vec<W<'static>>, signed: bool| {
        if signed {
            out.extend([W::I32Const(right.min(esize - 1) as i32), shr_s.clone()]);
        } else if right >= esize {
            out.extend([W::Drop, W::V128Const(0)]);
        } else {
            out.extend([W::I32Const(right as i32), shr_u.clone()]);
        }
    };
    match (opcode, u) {
        (0b10000, false) => {
            // SHRN, SHRN2: the wide elements shifted right (unsigned), their low halves; SHRN2 into the high half
            if esize == 64 {
                return false;
            }
            let wide = [W::I16x8ShrU, W::I32x4ShrU, W::I64x2ShrU][k as usize].clone();
            let half = (esize / 8) as usize;
            // the low `half` bytes of each wide element, in order, into the low 8 bytes
            let mut lanes = [0u8; 16];
            for (j, l) in lanes.iter_mut().enumerate().take(8) {
                *l = ((j / half) * 2 * half + j % half) as u8;
            }
            if q {
                // the result's low half is d's; its high half the narrowed elements
                load(out, rd);
                load(out, rn);
                out.extend([W::I32Const(right as i32), wide]);
                let mut both = [0u8; 16];
                for j in 0..16 {
                    both[j] = if j < 8 { j as u8 } else { 16 + lanes[j - 8] };
                }
                out.push(W::I8x16Shuffle(both));
            } else {
                load(out, rn);
                out.extend([W::I32Const(right as i32), wide]);
                out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
                low_half(out);
            }
            return true;
        }
        (0b10100, _) => {
            // SSHLL, USHLL (SXTL, UXTL): the low (or, with Q, the high) elements, widened, shifted left
            if esize == 64 {
                return false;
            }
            let ext = match (k, u, q) {
                (0, false, false) => W::I16x8ExtendLowI8x16S,
                (0, false, true) => W::I16x8ExtendHighI8x16S,
                (0, true, false) => W::I16x8ExtendLowI8x16U,
                (0, true, true) => W::I16x8ExtendHighI8x16U,
                (1, false, false) => W::I32x4ExtendLowI16x8S,
                (1, false, true) => W::I32x4ExtendHighI16x8S,
                (1, true, false) => W::I32x4ExtendLowI16x8U,
                (1, true, true) => W::I32x4ExtendHighI16x8U,
                (_, false, false) => W::I64x2ExtendLowI32x4S,
                (_, false, true) => W::I64x2ExtendHighI32x4S,
                (_, true, false) => W::I64x2ExtendLowI32x4U,
                (_, true, true) => W::I64x2ExtendHighI32x4U,
            };
            let wshl = [W::I16x8Shl, W::I32x4Shl, W::I64x2Shl][k as usize].clone();
            load(out, rn);
            out.push(ext);
            if left > 0 {
                out.extend([W::I32Const(left as i32), wshl]);
            }
            return true;
        }
        _ => {}
    }
    if esize == 64 && !q {
        return false;
    }
    let m = if esize == 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    };
    // a lane mask, repeated
    let rep = |v: u64| -> u64 {
        let mut r = 0u64;
        let mut s = 0;
        while s < 64 {
            r |= (v & m) << s;
            s += esize;
        }
        r
    };
    match (opcode, u) {
        // SSHR, USHR
        (0b00000, _) => {
            load(out, rn);
            shr(out, !u);
        }
        // SSRA, USRA
        (0b00010, _) => {
            load(out, rd);
            load(out, rn);
            shr(out, !u);
            out.push(add);
        }
        // SHL
        (0b01010, false) => {
            load(out, rn);
            out.extend([W::I32Const(left as i32), shl]);
        }
        // SRI: d's bits that the shifted element does not cover, and the element shifted right
        (0b01000, true) => {
            if right >= esize {
                load(out, rd);
            } else {
                load(out, rd);
                out.extend([splat64(rep(!(m >> right))), W::V128And]);
                load(out, rn);
                out.extend([W::I32Const(right as i32), shr_u, W::V128Or]);
            }
        }
        // SLI
        (0b01010, true) => {
            load(out, rd);
            out.extend([splat64(rep(!(m << left))), W::V128And]);
            load(out, rn);
            out.extend([W::I32Const(left as i32), shl, W::V128Or]);
        }
        _ => return false,
    }
    finish(out, q);
    true
}

/// The modified immediates: MOVI, MVNI, ORR, BIC, FMOV (vector, immediate). The immediate is the reference's.
fn modified_imm(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let op = bit(i, 29);
    let cmode = bits(i, 15, 12);
    let rd = bits(i, 4, 0);
    let imm8 = ((bits(i, 18, 16) << 5) | bits(i, 9, 5)) as u64;
    if bit(i, 11) != 0 || (cmode == 0b1111 && op == 1 && !q) {
        return false;
    }
    let Some(imm) = crate::simd::expand_imm(op, cmode, imm8) else {
        return false;
    };
    let imm128 = (imm as u128) | ((imm as u128) << 64);
    match (cmode, op) {
        (c, 0) if c & 0b1001 == 0b0001 || c & 0b1101 == 0b1001 => {
            load(out, rd);
            out.extend([W::V128Const(imm128 as i128), W::V128Or]);
        }
        (c, 1) if c & 0b1001 == 0b0001 || c & 0b1101 == 0b1001 => {
            load(out, rd);
            out.extend([W::V128Const(!imm128 as i128), W::V128And]);
        }
        (c, 1) if c & 0b1001 == 0b0000 || c & 0b1101 == 0b1000 || c & 0b1110 == 0b1100 => {
            out.push(W::V128Const(!imm128 as i128));
        }
        _ => out.push(W::V128Const(imm128 as i128)),
    }
    finish(out, q);
    true
}

/// DUP (element), INS (element).
fn copy(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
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
    let bytes = (esize / 8) as usize;
    let idx = (imm5 >> (size + 1)) as usize;
    if op == 1 {
        // INS (element): element `src` of n into element `idx` of d
        if !q {
            return false;
        }
        let src = (imm4 >> size) as usize;
        let lanes: [u8; 16] = std::array::from_fn(|j| {
            if j / bytes == idx {
                (16 + src * bytes + j % bytes) as u8
            } else {
                j as u8
            }
        });
        load(out, rd);
        load(out, rn);
        out.push(W::I8x16Shuffle(lanes));
        return true;
    }
    if imm4 != 0 || (esize == 64 && !q) {
        return false;
    }
    // DUP (element)
    let lanes: [u8; 16] = std::array::from_fn(|j| (idx * bytes + j % bytes) as u8);
    load(out, rn);
    out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
    finish(out, q);
    true
}

/// UZP1, UZP2, TRN1, TRN2, ZIP1, ZIP2: a shuffle of n and m, its lanes worked out as the reference does.
fn permute(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 14, 12);
    if size == 3 && !q || opcode & 3 == 0 {
        return false;
    }
    let esize = 8u32 << size;
    let bytes = (esize / 8) as usize;
    let (rn, rm) = (bits(i, 9, 5), bits(i, 20, 16));
    let n = ((if q { 128 } else { 64 }) / esize) as usize;
    let part = (opcode >> 2) as usize;
    // for each element k of the result: (from m, element j)
    let source = |k: usize| -> (bool, usize) {
        match opcode & 3 {
            1 => {
                let j = 2 * k + part;
                if j < n { (false, j) } else { (true, j - n) }
            }
            2 => ((k & 1) != 0, (k & !1) + part),
            _ => ((k & 1) != 0, part * n / 2 + k / 2),
        }
    };
    let lanes: [u8; 16] = std::array::from_fn(|b| {
        let k = b / bytes;
        if k >= n {
            return b as u8;
        }
        let (from_m, j) = source(k);
        (if from_m { 16 } else { 0 } + j * bytes + b % bytes) as u8
    });
    load(out, rn);
    load(out, rm);
    out.push(W::I8x16Shuffle(lanes));
    finish(out, q);
    true
}

/// EXT: bytes `imm4..` of m:n (n the low part).
fn extract(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let imm4 = bits(i, 14, 11) as usize;
    if bits(i, 23, 22) != 0 || (!q && imm4 >= 8) {
        return false;
    }
    let (rn, rm) = (bits(i, 9, 5), bits(i, 20, 16));
    let bytes = if q { 16 } else { 8 };
    let lanes: [u8; 16] = std::array::from_fn(|k| {
        let j = imm4 + k;
        if k >= bytes {
            k as u8
        } else if j < bytes {
            j as u8
        } else {
            (16 + j - bytes) as u8
        }
    });
    load(out, rn);
    load(out, rm);
    out.push(W::I8x16Shuffle(lanes));
    finish(out, q);
    true
}

/// TBL, TBX: each byte of m picks a byte of the table (`len` registers from n), or zero (TBX: d's byte) past it.
fn table(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    if bits(i, 23, 22) != 0 {
        return false;
    }
    let len = bits(i, 14, 13) + 1;
    let tbx = bit(i, 12) != 0;
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    // each register of the table, for the indices it holds (a swizzle gives zero from 16 up, and for the
    // indices below its own, which wrap around to 240 and more)
    for k in 0..len {
        load(out, (rn + k) % 32);
        load(out, rm);
        if k > 0 {
            out.extend([
                W::V128Const(i128::from_le_bytes([(16 * k) as u8; 16])),
                W::I8x16Sub,
            ]);
        }
        out.push(W::I8x16Swizzle);
        if k > 0 {
            out.push(W::V128Or);
        }
    }
    if tbx {
        // d's bytes where the index is past the table
        load(out, rd);
        load(out, rm);
        out.extend([
            W::V128Const(i128::from_le_bytes([(16 * len) as u8; 16])),
            W::I8x16LtU,
            // (the table's byte where the mask is set)
            W::V128Bitselect,
        ]);
    }
    finish(out, q);
    true
}

/// The two-register miscellaneous group (vector): REV64, REV32, REV16, CNT, NOT, NEG, ABS, XTN, and the
/// comparisons with zero.
fn two_misc(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 16, 12);
    let rn = bits(i, 9, 5);
    let esize = 8usize << size;
    let bytes = esize / 8;
    match (opcode, u) {
        // REV64, REV32, REV16: the elements reversed within each container of 64, 32 or 16 bits
        (0b00000, false) | (0b00000, true) | (0b00001, false) => {
            let container = match (opcode, u) {
                (0b00000, false) => 8,
                (0b00000, true) => 4,
                _ => 2,
            };
            if bytes >= container {
                return false;
            }
            let lanes: [u8; 16] = std::array::from_fn(|b| {
                let c = b / container;
                let inside = b % container;
                let e = inside / bytes;
                let per = container / bytes;
                (c * container + (per - 1 - e) * bytes + inside % bytes) as u8
            });
            load(out, rn);
            out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
        }
        // CNT
        (0b00101, false) if size == 0 => {
            load(out, rn);
            out.push(W::I8x16Popcnt);
        }
        // NOT (MVN)
        (0b00101, true) if size == 0 => {
            load(out, rn);
            out.push(W::V128Not);
        }
        // ABS, NEG
        (0b01011, _) => {
            if size == 3 && !q {
                return false;
            }
            load(out, rn);
            out.push(match (u, size) {
                (false, 0) => W::I8x16Abs,
                (false, 1) => W::I16x8Abs,
                (false, 2) => W::I32x4Abs,
                (false, _) => W::I64x2Abs,
                (true, 0) => W::I8x16Neg,
                (true, 1) => W::I16x8Neg,
                (true, 2) => W::I32x4Neg,
                (true, _) => W::I64x2Neg,
            });
        }
        // CMGT, CMGE, CMEQ, CMLE, CMLT (zero)
        (0b01000, _) | (0b01001, _) | (0b01010, false) => {
            if size == 3 && !q {
                return false;
            }
            let k = size as usize;
            let w = match (opcode, u) {
                (0b01000, false) => [W::I8x16GtS, W::I16x8GtS, W::I32x4GtS, W::I64x2GtS][k].clone(),
                (0b01000, true) => [W::I8x16GeS, W::I16x8GeS, W::I32x4GeS, W::I64x2GeS][k].clone(),
                (0b01001, false) => [W::I8x16Eq, W::I16x8Eq, W::I32x4Eq, W::I64x2Eq][k].clone(),
                (0b01001, true) => [W::I8x16LeS, W::I16x8LeS, W::I32x4LeS, W::I64x2LeS][k].clone(),
                _ => [W::I8x16LtS, W::I16x8LtS, W::I32x4LtS, W::I64x2LtS][k].clone(),
            };
            load(out, rn);
            out.extend([W::V128Const(0), w]);
        }
        // XTN, XTN2: the low halves of the wide elements
        (0b10010, false) => {
            if size == 3 {
                return false;
            }
            let lanes: [u8; 16] =
                std::array::from_fn(|j| ((j % 8) / bytes * 2 * bytes + j % bytes) as u8);
            if q {
                let rd = bits(i, 4, 0);
                let both: [u8; 16] =
                    std::array::from_fn(|j| if j < 8 { j as u8 } else { 16 + lanes[j - 8] });
                load(out, rd);
                load(out, rn);
                out.push(W::I8x16Shuffle(both));
                return true;
            }
            load(out, rn);
            out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
            low_half(out);
            return true;
        }
        _ => return false,
    }
    finish(out, q);
    true
}

/// The lane operation for a size (0..3: 8..64 bits): add, signed or unsigned max, min.
fn lane_op(op: u32, u: bool, size: u32) -> Option<W<'static>> {
    let k = size as usize;
    Some(match (op, u) {
        (0, _) => [W::I8x16Add, W::I16x8Add, W::I32x4Add, W::I64x2Add][k].clone(),
        (1, false) if k < 3 => [W::I8x16MaxS, W::I16x8MaxS, W::I32x4MaxS][k].clone(),
        (1, true) if k < 3 => [W::I8x16MaxU, W::I16x8MaxU, W::I32x4MaxU][k].clone(),
        (2, false) if k < 3 => [W::I8x16MinS, W::I16x8MinS, W::I32x4MinS][k].clone(),
        (2, true) if k < 3 => [W::I8x16MinU, W::I16x8MinU, W::I32x4MinU][k].clone(),
        _ => return None,
    })
}

/// ADDP, SMAXP, SMINP, UMAXP, UMINP (vector): the even and the odd elements of n then m, each pair by the operation.
fn pairwise(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 11);
    if size == 3 && (opcode != 0b10111 || !q) || opcode == 0b10111 && u {
        return false;
    }
    let op = match opcode {
        0b10100 => 1,
        0b10101 => 2,
        _ => 0,
    };
    let Some(w) = lane_op(op, u, size) else {
        return false;
    };
    let (rn, rm) = (bits(i, 9, 5), bits(i, 20, 16));
    let bytes = 1usize << size;
    let half = if q { 16 } else { 8 };
    // the bytes of element k of the result's first operand (`odd`: of its second): from n for the first half, m after
    let pick = |odd: bool| -> [u8; 16] {
        std::array::from_fn(|b| {
            let k = b / bytes;
            let per = half / bytes / 2;
            if b >= half {
                return 0;
            }
            let (from, j) = if k < per { (0, 2 * k) } else { (16, 2 * (k - per)) };
            (from + (j + odd as usize) * bytes + b % bytes) as u8
        })
    };
    load(out, rn);
    load(out, rm);
    out.push(W::I8x16Shuffle(pick(false)));
    load(out, rn);
    load(out, rm);
    out.push(W::I8x16Shuffle(pick(true)));
    out.push(w);
    finish(out, q);
    true
}

/// ADDV, SMAXV, UMAXV, SMINV, UMINV: the elements reduced by halves into element 0, the rest zero.
fn across(i: u32, load: Load, out: &mut Vec<W<'static>>, tmp: u32) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 16, 12);
    if size == 3 || (size == 2 && !q) {
        return false;
    }
    let op = match (opcode, u) {
        (0b11011, false) => 0,
        (0b01010, _) => 1,
        (0b11010, _) => 2,
        _ => return false,
    };
    let Some(w) = lane_op(op, u, size) else {
        return false;
    };
    let rn = bits(i, 9, 5);
    let bytes = 1usize << size;
    let mut step = if q { 8 } else { 4 };
    load(out, rn);
    while step >= bytes {
        // (the value and a copy of it moved down by `step` bytes, the operation of the two)
        let down: [u8; 16] = std::array::from_fn(|j| ((j + step) % 16) as u8);
        out.extend([
            W::LocalSet(tmp),
            W::LocalGet(tmp),
            W::LocalGet(tmp),
            W::LocalGet(tmp),
            W::I8x16Shuffle(down),
            w.clone(),
        ]);
        step /= 2;
    }
    let keep: u128 = if bytes == 16 { u128::MAX } else { (1u128 << (8 * bytes)) - 1 };
    out.extend([W::V128Const(keep as i128), W::V128And]);
    true
}

/// The three-different group (vector), but the saturating and polynomial forms: UADDL, SADDL, UADDW, SADDW, USUBL,
/// SSUBL, USUBW, SSUBW, UABAL, SABAL, UABDL, SABDL, UMLAL, SMLAL, UMLSL, SMLSL, UMULL, SMULL (the low or, the "2"
/// forms, the high half of the narrow operands), ADDHN, SUBHN, RADDHN, RSUBHN.
fn three_diff(i: u32, load: Load, out: &mut Vec<W<'static>>) -> bool {
    let q = bit(i, 30) != 0;
    let u = bit(i, 29) != 0;
    let size = bits(i, 23, 22);
    let opcode = bits(i, 15, 12);
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    if size == 3 {
        return false;
    }
    let k = size as usize;
    // the wide lanes' operations
    let add = [W::I16x8Add, W::I32x4Add, W::I64x2Add][k].clone();
    let sub = [W::I16x8Sub, W::I32x4Sub, W::I64x2Sub][k].clone();
    let abs = [W::I16x8Abs, W::I32x4Abs, W::I64x2Abs][k].clone();
    // a narrow operand widened (its low or high half, signed or not), and the widening product
    let ext = match (k, u, q) {
        (0, false, false) => W::I16x8ExtendLowI8x16S,
        (0, false, true) => W::I16x8ExtendHighI8x16S,
        (0, true, false) => W::I16x8ExtendLowI8x16U,
        (0, true, true) => W::I16x8ExtendHighI8x16U,
        (1, false, false) => W::I32x4ExtendLowI16x8S,
        (1, false, true) => W::I32x4ExtendHighI16x8S,
        (1, true, false) => W::I32x4ExtendLowI16x8U,
        (1, true, true) => W::I32x4ExtendHighI16x8U,
        (_, false, false) => W::I64x2ExtendLowI32x4S,
        (_, false, true) => W::I64x2ExtendHighI32x4S,
        (_, true, false) => W::I64x2ExtendLowI32x4U,
        (_, true, true) => W::I64x2ExtendHighI32x4U,
    };
    let extmul = match (k, u, q) {
        (0, false, false) => W::I16x8ExtMulLowI8x16S,
        (0, false, true) => W::I16x8ExtMulHighI8x16S,
        (0, true, false) => W::I16x8ExtMulLowI8x16U,
        (0, true, true) => W::I16x8ExtMulHighI8x16U,
        (1, false, false) => W::I32x4ExtMulLowI16x8S,
        (1, false, true) => W::I32x4ExtMulHighI16x8S,
        (1, true, false) => W::I32x4ExtMulLowI16x8U,
        (1, true, true) => W::I32x4ExtMulHighI16x8U,
        (_, false, false) => W::I64x2ExtMulLowI32x4S,
        (_, false, true) => W::I64x2ExtMulHighI32x4S,
        (_, true, false) => W::I64x2ExtMulLowI32x4U,
        (_, true, true) => W::I64x2ExtMulHighI32x4U,
    };
    match opcode {
        0b0000 | 0b0010 => {
            load(out, rn);
            out.push(ext.clone());
            load(out, rm);
            out.push(ext);
            out.push(if opcode == 0 { add } else { sub });
        }
        0b0001 | 0b0011 => {
            load(out, rn);
            load(out, rm);
            out.push(ext);
            out.push(if opcode == 1 { add } else { sub });
        }
        0b0111 => {
            load(out, rn);
            out.push(ext.clone());
            load(out, rm);
            out.push(ext);
            out.extend([sub, abs]);
        }
        0b0101 => {
            load(out, rd);
            load(out, rn);
            out.push(ext.clone());
            load(out, rm);
            out.push(ext);
            out.extend([sub, abs, add]);
        }
        0b1100 => {
            load(out, rn);
            load(out, rm);
            out.push(extmul);
        }
        0b1000 | 0b1010 => {
            load(out, rd);
            load(out, rn);
            load(out, rm);
            out.push(extmul);
            out.push(if opcode == 0b1000 { add } else { sub });
        }
        0b0100 | 0b0110 => {
            // the wide sum or difference (rounded: plus half the narrow lane), its high halves narrowed
            load(out, rn);
            load(out, rm);
            out.push(if opcode == 0b0100 { add } else { sub });
            let esize = 8u32 << size;
            if u {
                let half = 1u64 << (esize - 1);
                let mut v = 0u128;
                for j in 0..(64 / esize) {
                    v |= (half as u128) << (2 * esize * j);
                }
                out.extend([W::V128Const(v as i128), [W::I16x8Add, W::I32x4Add, W::I64x2Add][k].clone()]);
            }
            let wide = [W::I16x8ShrU, W::I32x4ShrU, W::I64x2ShrU][k].clone();
            out.extend([W::I32Const(esize as i32), wide]);
            let bytes = (esize / 8) as usize;
            let lanes: [u8; 16] = std::array::from_fn(|j| ((j % 8) / bytes * 2 * bytes + j % bytes) as u8);
            if q {
                let both: [u8; 16] = std::array::from_fn(|j| if j < 8 { j as u8 } else { 16 + lanes[j - 8] });
                let narrowed = std::mem::take(out);
                load(out, rd);
                out.extend(narrowed);
                out.push(W::I8x16Shuffle(both));
            } else {
                out.extend([W::V128Const(0), W::I8x16Shuffle(lanes)]);
                low_half(out);
            }
            return true;
        }
        _ => return false,
    }
    true
}
