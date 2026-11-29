//! Vector and floating-point operations translated code computes itself, in wasm's SIMD and floating-point
//! instructions, instead of calling the runtime (`rt_vop`, `rt_fop`), which works them out one by one through
//! `exec::vop_eval` and `exec::fop_eval`. Each gives what those give, bit for bit (`tests/simd.rs` compares them on
//! values that include NaNs, infinities, zeros of both signs, denormals and conversions out of range).
//!
//! (2026-11-28) Omarchy's desktop, drawn by the CPU: a quarter of the processors' time went into the runtime's
//! vector and floating-point calls, a key press took 84 s to show on the screen. The compilers of the four workloads
//! hardly use these operations.
//!
//! Where both do floating-point arithmetic of their own (a NaN made from operands that are not NaNs, the square root
//! of a NaN), both are the host's instructions: the runtime's Rust and the translated code's wasm come to the same
//! instructions of the host.

use wasm_encoder::Instruction as W;

use crate::arch::rflags::{CF, PF, ZF};
use crate::ops::{FOp, VOp};

const QUIET32: u32 = 0x0040_0000;
const QUIET64: u64 = 0x0008_0000_0000_0000;

fn splat32(v: u32) -> W<'static> {
    W::V128Const(i128::from_le_bytes(
        [v.to_le_bytes(); 4].concat().try_into().unwrap(),
    ))
}
fn splat64(v: u64) -> W<'static> {
    W::V128Const(i128::from_le_bytes(
        [v.to_le_bytes(); 2].concat().try_into().unwrap(),
    ))
}

/// The vector operation `op` of the v128 locals `a` and `b`, onto the stack; false: not computed here (the runtime
/// does it).
pub fn vop_inline(op: VOp, a: u32, b: u32, out: &mut Vec<W<'static>>) -> bool {
    use VOp::*;
    let ab = |out: &mut Vec<W<'static>>, w: W<'static>| {
        out.extend([W::LocalGet(a), W::LocalGet(b), w]);
    };
    match op {
        SubSatU8 => ab(out, W::I8x16SubSatU),
        SubSatU16 => ab(out, W::I16x8SubSatU),
        AddSatU8 => ab(out, W::I8x16AddSatU),
        AddSatU16 => ab(out, W::I16x8AddSatU),
        AddSatS8 => ab(out, W::I8x16AddSatS),
        AddSatS16 => ab(out, W::I16x8AddSatS),
        SubSatS8 => ab(out, W::I8x16SubSatS),
        SubSatS16 => ab(out, W::I16x8SubSatS),
        MulLo16 => ab(out, W::I16x8Mul),
        MulLo32 => ab(out, W::I32x4Mul),
        MinS16 => ab(out, W::I16x8MinS),
        MaxS16 => ab(out, W::I16x8MaxS),
        AvgU8 => ab(out, W::I8x16AvgrU),
        AvgU16 => ab(out, W::I16x8AvgrU),
        MAddWd => ab(out, W::I32x4DotI16x8S),
        // (the operands of the packs are signed; wasm's narrowing reads them so too)
        PackSs16To8 => ab(out, W::I8x16NarrowI16x8S),
        PackUs16To8 => ab(out, W::I8x16NarrowI16x8U),
        PackSs32To16 => ab(out, W::I16x8NarrowI32x4S),
        MulU32x2 => {
            // the low halves of the 64-bit lanes, multiplied: the product of two 32-bit numbers fits 64 bits
            out.extend([
                W::LocalGet(a),
                splat64(0xffff_ffff),
                W::V128And,
                W::LocalGet(b),
                splat64(0xffff_ffff),
                W::V128And,
                W::I64x2Mul,
            ]);
        }
        MulHiS16 | MulHiU16 => {
            // the 32-bit products of the low and of the high four lanes, their high halves narrowed back (they fit:
            // no saturation happens)
            let (lo, hi, shr, narrow) = if op == MulHiS16 {
                (
                    W::I32x4ExtMulLowI16x8S,
                    W::I32x4ExtMulHighI16x8S,
                    W::I32x4ShrS,
                    W::I16x8NarrowI32x4S,
                )
            } else {
                (
                    W::I32x4ExtMulLowI16x8U,
                    W::I32x4ExtMulHighI16x8U,
                    W::I32x4ShrU,
                    W::I16x8NarrowI32x4U,
                )
            };
            out.extend([
                W::LocalGet(a),
                W::LocalGet(b),
                lo,
                W::I32Const(16),
                shr.clone(),
                W::LocalGet(a),
                W::LocalGet(b),
                hi,
                W::I32Const(16),
                shr,
                narrow,
            ]);
        }
        SadBw => {
            // |x - y| of each byte, summed in pairs to 16 bits, then to 32; each 64-bit half is the sum of its two
            // 32-bit sums (the low one kept, the high one moved down): the sums are made twice, for the two
            let sums = [
                W::LocalGet(a),
                W::LocalGet(b),
                W::I8x16MaxU,
                W::LocalGet(a),
                W::LocalGet(b),
                W::I8x16MinU,
                W::I8x16Sub,
                W::I16x8ExtAddPairwiseI8x16U,
                W::I32x4ExtAddPairwiseI16x8U,
            ];
            out.extend(sums.clone());
            out.extend([splat64(0xffff_ffff), W::V128And]);
            out.extend(sums);
            out.extend([W::I32Const(32), W::I64x2ShrU, W::I64x2Add]);
        }
        AddF32 | SubF32 | MulF32 | DivF32 => {
            let w = match op {
                AddF32 => W::F32x4Add,
                SubF32 => W::F32x4Sub,
                MulF32 => W::F32x4Mul,
                _ => W::F32x4Div,
            };
            nan_first(out, a, b, w, false);
        }
        AddF64 | SubF64 | MulF64 | DivF64 => {
            let w = match op {
                AddF64 => W::F64x2Add,
                SubF64 => W::F64x2Sub,
                MulF64 => W::F64x2Mul,
                _ => W::F64x2Div,
            };
            nan_first(out, a, b, w, true);
        }
        // (a when a < b, else b: no NaN is quieted, a NaN on either side gives b)
        MinF32 => pick(out, a, b, W::F32x4Lt),
        MaxF32 => pick(out, a, b, W::F32x4Gt),
        MinF64 => pick(out, a, b, W::F64x2Lt),
        MaxF64 => pick(out, a, b, W::F64x2Gt),
        SqrtF32 => out.extend([W::LocalGet(b), W::F32x4Sqrt]),
        SqrtF64 => out.extend([W::LocalGet(b), W::F64x2Sqrt]),
        CmpF32(p) => compare(out, a, b, p, false),
        CmpF64(p) => compare(out, a, b, p, true),
        // x86-64-v2's
        MinS8 => ab(out, W::I8x16MinS),
        MaxS8 => ab(out, W::I8x16MaxS),
        MinU16 => ab(out, W::I16x8MinU),
        MaxU16 => ab(out, W::I16x8MaxU),
        MinS32 => ab(out, W::I32x4MinS),
        MaxS32 => ab(out, W::I32x4MaxS),
        MinU32 => ab(out, W::I32x4MinU),
        MaxU32 => ab(out, W::I32x4MaxU),
        Eq64 => ab(out, W::I64x2Eq),
        Gt64S => ab(out, W::I64x2GtS),
        PackUs32To16 => ab(out, W::I16x8NarrowI32x4U),
        // (wasm's absolute value of the most negative number is itself, as x86's read unsigned)
        Abs8 => out.extend([W::LocalGet(b), W::I8x16Abs]),
        Abs16 => out.extend([W::LocalGet(b), W::I16x8Abs]),
        Abs32 => out.extend([W::LocalGet(b), W::I32x4Abs]),
        // a byte of a for each byte of b: its low four bits, or zero for its top bit (swizzle gives zero from 16 up)
        Shufb => out.extend([
            W::LocalGet(a),
            W::LocalGet(b),
            W::V128Const(i128::from_le_bytes([0x8f; 16])),
            W::V128And,
            W::I8x16Swizzle,
        ]),
        Align(n) => {
            // bytes n.. of b:a (a the high half)
            let n = n as usize;
            if n >= 32 {
                out.push(W::V128Const(0));
            } else if n >= 16 {
                out.extend([W::LocalGet(a), W::V128Const(0)]);
                out.push(W::I8x16Shuffle(std::array::from_fn(|k| (k + n - 16) as u8)));
            } else {
                out.extend([W::LocalGet(b), W::LocalGet(a)]);
                out.push(W::I8x16Shuffle(std::array::from_fn(|k| (k + n) as u8)));
            }
        }
        Blend16(m) | Blend32(m) | Blend64(m) => {
            let w = match op {
                Blend16(_) => 2,
                Blend32(_) => 4,
                _ => 8,
            };
            out.extend([W::LocalGet(a), W::LocalGet(b)]);
            out.push(W::I8x16Shuffle(std::array::from_fn(|k| {
                (k + if m >> (k / w) & 1 != 0 { 16 } else { 0 }) as u8
            })));
        }
        Extend { from, to, signed } => {
            out.push(W::LocalGet(b));
            let mut at = from;
            while at < to {
                out.push(match (at, signed) {
                    (1, true) => W::I16x8ExtendLowI8x16S,
                    (1, false) => W::I16x8ExtendLowI8x16U,
                    (2, true) => W::I32x4ExtendLowI16x8S,
                    (2, false) => W::I32x4ExtendLowI16x8U,
                    (_, true) => W::I64x2ExtendLowI32x4S,
                    (_, false) => W::I64x2ExtendLowI32x4U,
                });
                at *= 2;
            }
        }
        MulS32x2 => {
            // the low halves of the 64-bit lanes sign-extended, multiplied (the product fits 64 bits)
            for x in [a, b] {
                out.extend([
                    W::LocalGet(x),
                    W::I32Const(32),
                    W::I64x2Shl,
                    W::I32Const(32),
                    W::I64x2ShrS,
                ]);
            }
            out.push(W::I64x2Mul);
        }
        MulHrsW => {
            // wasm's rounding Q15 product saturates the one case x86's wraps: -32768 times -32768 (0x7fff, not
            // 0x8000), which the exclusive or with that case's mask turns back
            let min = W::V128Const(i128::from_le_bytes(
                [0x00, 0x80].repeat(8).try_into().unwrap(),
            ));
            out.extend([
                W::LocalGet(a),
                W::LocalGet(b),
                W::I16x8Q15MulrSatS,
                W::LocalGet(a),
                min.clone(),
                W::I16x8Eq,
                W::LocalGet(b),
                min,
                W::I16x8Eq,
                W::V128And,
                W::V128Xor,
            ]);
        }
        Sign8 | Sign16 | Sign32 => {
            let (sub, lt, ne) = match op {
                Sign8 => (W::I8x16Sub, W::I8x16LtS, W::I8x16Ne),
                Sign16 => (W::I16x8Sub, W::I16x8LtS, W::I16x8Ne),
                _ => (W::I32x4Sub, W::I32x4LtS, W::I32x4Ne),
            };
            // -a where b < 0, a elsewhere; then zero where b is zero
            out.extend([
                W::V128Const(0),
                W::LocalGet(a),
                sub,
                W::LocalGet(a),
                W::LocalGet(b),
                W::V128Const(0),
                lt,
                W::V128Bitselect,
                W::LocalGet(b),
                W::V128Const(0),
                ne,
                W::V128And,
            ]);
        }
        MAddUbSw => {
            // a's bytes unsigned, b's signed, in the even and the odd bytes of each 16-bit lane; their products fit
            // 16 bits, the two of a lane are added with signed saturation
            let even_a = [
                W::LocalGet(a),
                W::I32Const(8),
                W::I16x8Shl,
                W::I32Const(8),
                W::I16x8ShrU,
            ];
            let even_b = [
                W::LocalGet(b),
                W::I32Const(8),
                W::I16x8Shl,
                W::I32Const(8),
                W::I16x8ShrS,
            ];
            out.extend(even_a);
            out.extend(even_b);
            out.push(W::I16x8Mul);
            out.extend([W::LocalGet(a), W::I32Const(8), W::I16x8ShrU]);
            out.extend([W::LocalGet(b), W::I32Const(8), W::I16x8ShrS]);
            out.extend([W::I16x8Mul, W::I16x8AddSatS]);
        }
        HAdd16 | HAddSat16 | HSub16 | HSubSat16 | HAdd32 | HSub32 => {
            // the even lanes of a then of b, against the odd ones
            let w = if matches!(op, HAdd32 | HSub32) { 4 } else { 2 };
            let pick = |odd: usize| -> [u8; 16] {
                std::array::from_fn(|k| {
                    let lane = k / w;
                    let from = if lane < 8 / w { 0 } else { 16 };
                    (from + (2 * (lane % (8 / w)) + odd) * w + k % w) as u8
                })
            };
            out.extend([W::LocalGet(a), W::LocalGet(b), W::I8x16Shuffle(pick(0))]);
            out.extend([W::LocalGet(a), W::LocalGet(b), W::I8x16Shuffle(pick(1))]);
            out.push(match op {
                HAdd16 => W::I16x8Add,
                HAddSat16 => W::I16x8AddSatS,
                HSub16 => W::I16x8Sub,
                HSubSat16 => W::I16x8SubSatS,
                HAdd32 => W::I32x4Add,
                _ => W::I32x4Sub,
            });
        }
        RoundF32(m) | RoundF64(m) => {
            // b rounded as the immediate says (its bit 2: MXCSR's mode, nearest here); a NaN comes back quieted
            let f64 = matches!(op, RoundF64(_));
            let mode = if m & 4 != 0 { 0 } else { m & 3 };
            // (bitselect: the quieted b where b is a NaN, the rounded value elsewhere)
            out.push(W::LocalGet(b));
            out.extend(if f64 {
                [splat64(QUIET64), W::V128Or]
            } else {
                [splat32(QUIET32), W::V128Or]
            });
            out.push(W::LocalGet(b));
            out.push(match (mode, f64) {
                (0, true) => W::F64x2Nearest,
                (1, true) => W::F64x2Floor,
                (2, true) => W::F64x2Ceil,
                (_, true) => W::F64x2Trunc,
                (0, false) => W::F32x4Nearest,
                (1, false) => W::F32x4Floor,
                (2, false) => W::F32x4Ceil,
                (_, false) => W::F32x4Trunc,
            });
            out.extend([
                W::LocalGet(b),
                W::LocalGet(b),
                if f64 { W::F64x2Ne } else { W::F32x4Ne },
            ]);
            out.push(W::V128Bitselect);
        }
        _ => return false,
    }
    true
}

/// `w` of a and b, but where a lane of a is a NaN, a's lane quieted; else where b's is, b's quieted (x86's order).
fn nan_first(out: &mut Vec<W<'static>>, a: u32, b: u32, w: W<'static>, f64: bool) {
    let (quiet, ne) = if f64 {
        (splat64(QUIET64), W::F64x2Ne)
    } else {
        (splat32(QUIET32), W::F32x4Ne)
    };
    out.extend([
        // a quieted (taken where a is a NaN)
        W::LocalGet(a),
        quiet.clone(),
        W::V128Or,
        // b quieted where b is a NaN, else the result
        W::LocalGet(b),
        quiet,
        W::V128Or,
        W::LocalGet(a),
        W::LocalGet(b),
        w,
        W::LocalGet(b),
        W::LocalGet(b),
        ne.clone(),
        W::V128Bitselect,
        W::LocalGet(a),
        W::LocalGet(a),
        ne,
        W::V128Bitselect,
    ]);
}

/// a where `lt` (or gt) of a and b holds, else b.
fn pick(out: &mut Vec<W<'static>>, a: u32, b: u32, cmp: W<'static>) {
    out.extend([
        W::LocalGet(a),
        W::LocalGet(b),
        W::LocalGet(a),
        W::LocalGet(b),
        cmp,
        W::V128Bitselect,
    ]);
}

/// cmpps / cmppd with predicate `p & 7` (`exec::cmp_pred`): all ones where it holds.
fn compare(out: &mut Vec<W<'static>>, a: u32, b: u32, p: u8, f64: bool) {
    let (eq, ne, lt, le) = if f64 {
        (W::F64x2Eq, W::F64x2Ne, W::F64x2Lt, W::F64x2Le)
    } else {
        (W::F32x4Eq, W::F32x4Ne, W::F32x4Lt, W::F32x4Le)
    };
    let ab = [W::LocalGet(a), W::LocalGet(b)];
    match p & 7 {
        0 => out.extend(ab.into_iter().chain([eq])),
        1 => out.extend(ab.into_iter().chain([lt])),
        2 => out.extend(ab.into_iter().chain([le])),
        // unordered: a or b is a NaN
        3 => out.extend([
            W::LocalGet(a),
            W::LocalGet(a),
            ne.clone(),
            W::LocalGet(b),
            W::LocalGet(b),
            ne,
            W::V128Or,
        ]),
        4 => out.extend(ab.into_iter().chain([ne])),
        5 => out.extend(ab.into_iter().chain([lt, W::V128Not])),
        6 => out.extend(ab.into_iter().chain([le, W::V128Not])),
        // ordered: neither is a NaN
        _ => out.extend([
            W::LocalGet(a),
            W::LocalGet(a),
            eq.clone(),
            W::LocalGet(b),
            W::LocalGet(b),
            eq,
            W::V128And,
        ]),
    }
}

/// The scalar floating-point operation `op` of the i64 locals `a` and `b` (bit patterns; an f32 in the low half),
/// onto the stack as an i64; false: not computed here.
pub fn fop_inline(op: FOp, a: u32, b: u32, out: &mut Vec<W<'static>>) -> bool {
    use FOp::*;
    // the operands as floats
    let fa64 = [W::LocalGet(a), W::F64ReinterpretI64];
    let fb64 = [W::LocalGet(b), W::F64ReinterpretI64];
    let fa32 = [W::LocalGet(a), W::I32WrapI64, W::F32ReinterpretI32];
    let fb32 = [W::LocalGet(b), W::I32WrapI64, W::F32ReinterpretI32];
    // an f32 result as the low half of an i64
    let of32 = [W::I32ReinterpretF32, W::I64ExtendI32U];
    match op {
        // (a loop over the bytes: the runtime's)
        Crc32(_) => return false,
        AddF64 | SubF64 | MulF64 | DivF64 => {
            let w = match op {
                AddF64 => W::F64Add,
                SubF64 => W::F64Sub,
                MulF64 => W::F64Mul,
                _ => W::F64Div,
            };
            // a quieted if it is a NaN, else b quieted if it is, else the result
            out.extend([W::LocalGet(a), W::I64Const(QUIET64 as i64), W::I64Or]);
            out.extend([W::LocalGet(b), W::I64Const(QUIET64 as i64), W::I64Or]);
            out.extend(fa64.clone());
            out.extend(fb64.clone());
            out.extend([w, W::I64ReinterpretF64]);
            out.extend(fb64.clone());
            out.extend(fb64);
            out.extend([W::F64Ne, W::Select]);
            out.extend(fa64.clone());
            out.extend(fa64);
            out.extend([W::F64Ne, W::Select]);
        }
        AddF32 | SubF32 | MulF32 | DivF32 => {
            let w = match op {
                AddF32 => W::F32Add,
                SubF32 => W::F32Sub,
                MulF32 => W::F32Mul,
                _ => W::F32Div,
            };
            out.extend([
                W::LocalGet(a),
                W::I32WrapI64,
                W::I32Const(QUIET32 as i32),
                W::I32Or,
                W::I64ExtendI32U,
            ]);
            out.extend([
                W::LocalGet(b),
                W::I32WrapI64,
                W::I32Const(QUIET32 as i32),
                W::I32Or,
                W::I64ExtendI32U,
            ]);
            out.extend(fa32.clone());
            out.extend(fb32.clone());
            out.push(w);
            out.extend(of32);
            out.extend(fb32.clone());
            out.extend(fb32);
            out.extend([W::F32Ne, W::Select]);
            out.extend(fa32.clone());
            out.extend(fa32);
            out.extend([W::F32Ne, W::Select]);
        }
        MinF64 | MaxF64 => {
            out.extend([W::LocalGet(a), W::LocalGet(b)]);
            out.extend(fa64);
            out.extend(fb64);
            out.extend([if op == MinF64 { W::F64Lt } else { W::F64Gt }, W::Select]);
        }
        MinF32 | MaxF32 => {
            out.extend([
                W::LocalGet(a),
                W::I64Const(0xffff_ffff),
                W::I64And,
                W::LocalGet(b),
                W::I64Const(0xffff_ffff),
                W::I64And,
            ]);
            out.extend(fa32);
            out.extend(fb32);
            out.extend([if op == MinF32 { W::F32Lt } else { W::F32Gt }, W::Select]);
        }
        SqrtF64 => out.extend(fb64.into_iter().chain([W::F64Sqrt, W::I64ReinterpretF64])),
        SqrtF32 => {
            out.extend(fb32);
            out.push(W::F32Sqrt);
            out.extend(of32);
        }
        I64ToF64 => out.extend([W::LocalGet(a), W::F64ConvertI64S, W::I64ReinterpretF64]),
        I32ToF64 => out.extend([
            W::LocalGet(a),
            W::I32WrapI64,
            W::F64ConvertI32S,
            W::I64ReinterpretF64,
        ]),
        I64ToF32 => {
            out.extend([W::LocalGet(a), W::F32ConvertI64S]);
            out.extend(of32);
        }
        I32ToF32 => {
            out.extend([W::LocalGet(a), W::I32WrapI64, W::F32ConvertI32S]);
            out.extend(of32);
        }
        F32ToF64 => {
            out.extend(fa32);
            out.extend([W::F64PromoteF32, W::I64ReinterpretF64]);
        }
        F64ToF32 => {
            out.extend(fa64);
            out.push(W::F32DemoteF64);
            out.extend(of32);
        }
        F64ToI64Trunc | F64ToI32Trunc | F32ToI64Trunc | F32ToI32Trunc | F64ToI64Round
        | F64ToI32Round => {
            // the operand as an f64 (rounded to an integer first for the rounding forms), on the stack once for each
            // use
            let operand: Vec<W<'static>> = match op {
                F32ToI64Trunc | F32ToI32Trunc => {
                    fa32.into_iter().chain([W::F64PromoteF32]).collect()
                }
                F64ToI64Round | F64ToI32Round => fa64.into_iter().chain([W::F64Nearest]).collect(),
                _ => fa64.to_vec(),
            };
            let wide = matches!(op, F64ToI64Trunc | F32ToI64Trunc | F64ToI64Round);
            // x86's "integer indefinite" where the value is a NaN or out of range, else the truncated value
            if wide {
                out.push(W::I64Const(i64::MIN));
                out.extend(operand.clone());
                out.push(W::I64TruncSatF64S);
            } else {
                out.push(W::I64Const(0x8000_0000));
                out.extend(operand.clone());
                out.extend([W::I32TruncSatF64S, W::I64ExtendI32U]);
            }
            let (high, low) = if wide {
                // (2^63 and -2^63: what exec::fop_eval's decimal bounds are as doubles)
                ((1u64 << 63) as f64, -((1u64 << 63) as f64))
            } else {
                (2147483648.0, -2147483649.0)
            };
            // NaN
            out.extend(operand.clone());
            out.extend(operand.clone());
            out.push(W::F64Ne);
            // too high
            out.extend(operand.clone());
            out.extend([W::F64Const(high.into()), W::F64Ge, W::I32Or]);
            // too low (the bounds and their comparisons are exec::fop_eval's)
            out.extend(operand);
            out.push(W::F64Const(low.into()));
            out.push(if wide { W::F64Lt } else { W::F64Le });
            out.extend([W::I32Or, W::Select]);
        }
        CmpFlagsF64 | CmpFlagsF32 | CmpPredF64 | CmpPredF32 => {
            // the code of exec::f64_cmp_code (4 unordered, 1 less, 2 equal, 0 greater), or the flags it stands
            // for (comisd)
            let f64 = matches!(op, CmpFlagsF64 | CmpPredF64);
            let flags = matches!(op, CmpFlagsF64 | CmpFlagsF32);
            let (un, lt, eq) = if flags {
                (ZF | PF | CF, CF, ZF)
            } else {
                (4, 1, 2)
            };
            let (x, y, ne, flt, feq): (&[W<'static>], &[W<'static>], _, _, _) = if f64 {
                (&fa64, &fb64, W::F64Ne, W::F64Lt, W::F64Eq)
            } else {
                (&fa32, &fb32, W::F32Ne, W::F32Lt, W::F32Eq)
            };
            out.push(W::I64Const(un as i64));
            out.push(W::I64Const(lt as i64));
            out.push(W::I64Const(eq as i64));
            out.push(W::I64Const(0));
            out.extend(x.iter().cloned());
            out.extend(y.iter().cloned());
            out.extend([feq, W::Select]);
            out.extend(x.iter().cloned());
            out.extend(y.iter().cloned());
            out.extend([flt, W::Select]);
            out.extend(x.iter().cloned());
            out.extend(x.iter().cloned());
            out.push(ne.clone());
            out.extend(y.iter().cloned());
            out.extend(y.iter().cloned());
            out.extend([ne, W::I32Or, W::Select]);
        }
    }
    true
}
