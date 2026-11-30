//! Scalar floating-point arithmetic that translated code computes itself, in wasm's floating-point instructions,
//! with the flags FPSR gathers (`fpu::flag`) as the reference gives them (`crate::fpu`, Arm's rules, tininess before
//! rounding): each form says whether its result holds, and where it does not (a NaN, an infinity, a result near the
//! limits of the format, where the error-free checks below do not hold) the reference runs the instruction. Only with
//! FPCR's rounding to nearest, no flush to zero and no default NaN (the emitter looks).
//!
//! Inexactness is decided exactly: a sum's error by Knuth's TwoSum, a product's by Dekker's split (each error-free
//! while nothing overflows or underflows: the forms ask for operands well inside the format), a quotient q of a by b is
//! exact if q * b is a, a square root r of a if r * r is a. Single precision is computed in double precision, where the
//! products of two singles are exact and rounding twice gives what rounding once does (53 >= 2 * 24 + 2).
//! `tests/a64_fp.rs` compares every form with the reference on special and random values.

use wasm_encoder::Instruction as W;

/// FPSR's cumulative flags.
pub const IOC: i32 = 1;
pub const DZC: i32 = 2;
pub const UFC: i32 = 8;
pub const IXC: i32 = 16;

/// A two-operand operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Nmul,
    Div,
    Max,
    Min,
    MaxNm,
    MinNm,
}

/// The locals the code works in: f64 temporaries; the result's bits (i64: a single's in the low half, the rest zero),
/// the flags to add to FPSR (i32) and whether the result holds (i32).
#[derive(Clone, Copy, Debug)]
pub struct Locals {
    pub f: [u32; 8],
    pub r: u32,
    pub flags: u32,
    pub ok: u32,
}

fn c(v: f64) -> W<'static> {
    W::F64Const(v.into())
}

/// The operand in i64 local `x` (its bits), as an f64 (a single, exactly).
fn operand(out: &mut Vec<W<'static>>, x: u32, double: bool) {
    out.push(W::LocalGet(x));
    if double {
        out.push(W::F64ReinterpretI64);
    } else {
        out.extend([W::I32WrapI64, W::F32ReinterpretI32, W::F64PromoteF32]);
    }
}

/// The f64 on the stack, rounded to the format, as the result's bits (into `l.r`); the rounded value as an f64 is left
/// in local `into`.
fn result(out: &mut Vec<W<'static>>, double: bool, l: Locals, into: u32) {
    if double {
        out.extend([W::LocalTee(into), W::I64ReinterpretF64, W::LocalSet(l.r)]);
    } else {
        out.extend([
            W::F32DemoteF64,
            W::I32ReinterpretF32,
            W::I64ExtendI32U,
            W::LocalTee(l.r),
            W::I32WrapI64,
            W::F32ReinterpretI32,
            W::F64PromoteF32,
            W::LocalSet(into),
        ]);
    }
}

/// Whether the f64 in local `x` is finite (an i32 on the stack): x - x is 0, not a NaN.
fn finite(out: &mut Vec<W<'static>>, x: u32) {
    out.extend([W::LocalGet(x), W::LocalGet(x), W::F64Sub, c(0.0), W::F64Eq]);
}

/// Whether |x| (local) is in [lo, hi] (an i32 on the stack).
fn within(out: &mut Vec<W<'static>>, x: u32, lo: f64, hi: f64) {
    out.extend([
        W::LocalGet(x),
        W::F64Abs,
        c(lo),
        W::F64Ge,
        W::LocalGet(x),
        W::F64Abs,
        c(hi),
        W::F64Le,
        W::I32And,
    ]);
}

/// Dekker's split of local `x` into `hi` and `lo` (x = hi + lo, each of at most 26 bits).
fn split(out: &mut Vec<W<'static>>, x: u32, hi: u32, lo: u32) {
    out.extend([
        c(134_217_729.0),
        W::LocalGet(x),
        W::F64Mul,
        W::LocalTee(hi),
        W::LocalGet(hi),
        W::LocalGet(x),
        W::F64Sub,
        W::F64Sub,
        W::LocalTee(hi),
        W::LocalGet(x),
        W::LocalGet(hi),
        W::F64Sub,
        W::LocalSet(lo),
        W::Drop,
    ]);
}

/// Whether x * y, rounded, is p and exact (an i32 on the stack): the error of the rounded product (in locals `x`, `y`,
/// `p` = x * y as rounded) is 0. Uses `t[0..4]`.
fn product_exact(out: &mut Vec<W<'static>>, x: u32, y: u32, p: u32, t: [u32; 4]) {
    let [xh, xl, yh, yl] = t;
    split(out, x, xh, xl);
    split(out, y, yh, yl);
    out.extend([
        W::LocalGet(xh),
        W::LocalGet(yh),
        W::F64Mul,
        W::LocalGet(p),
        W::F64Sub,
        W::LocalGet(xh),
        W::LocalGet(yl),
        W::F64Mul,
        W::F64Add,
        W::LocalGet(xl),
        W::LocalGet(yh),
        W::F64Mul,
        W::F64Add,
        W::LocalGet(xl),
        W::LocalGet(yl),
        W::F64Mul,
        W::F64Add,
        c(0.0),
        W::F64Eq,
    ]);
}

/// A flag (on the stack: the condition, an i32 of 0 or 1) added to `l.flags` as `flag`.
fn flag_if(out: &mut Vec<W<'static>>, l: Locals, flag: i32) {
    out.extend([
        W::I32Const(flag),
        W::I32Mul,
        W::LocalGet(l.flags),
        W::I32Or,
        W::LocalSet(l.flags),
    ]);
}

/// The code of FADD, FSUB, FMUL, FNMUL, FDIV, FMAX, FMIN, FMAXNM, FMINNM of the operands in i64 locals `a` and `b`
/// (their bits), double or single precision: it sets `l.r`, `l.flags` and `l.ok`.
pub fn binary(op: Bin, double: bool, a: u32, b: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, y, r, t0, t1, t2, t3, s] = l.f;
    operand(&mut out, a, double);
    out.push(W::LocalSet(x));
    operand(&mut out, b, double);
    out.push(W::LocalSet(y));
    out.extend([W::I32Const(0), W::LocalSet(l.flags)]);
    match op {
        Bin::Max | Bin::Min | Bin::MaxNm | Bin::MinNm => {
            // (without NaNs every one is wasm's: -0 is below +0)
            out.extend([
                W::LocalGet(x),
                W::LocalGet(y),
                if matches!(op, Bin::Max | Bin::MaxNm) { W::F64Max } else { W::F64Min },
            ]);
            result(&mut out, double, l, r);
            out.extend([
                W::LocalGet(x),
                W::LocalGet(x),
                W::F64Eq,
                W::LocalGet(y),
                W::LocalGet(y),
                W::F64Eq,
                W::I32And,
                W::LocalSet(l.ok),
            ]);
        }
        Bin::Add | Bin::Sub => {
            if op == Bin::Sub {
                out.extend([W::LocalGet(y), W::F64Neg, W::LocalSet(y)]);
            }
            // s = x + y, its error by TwoSum: bb = s - x; e = (x - (s - bb)) + (y - bb)
            out.extend([
                W::LocalGet(x),
                W::LocalGet(y),
                W::F64Add,
                W::LocalTee(s),
                W::LocalGet(x),
                W::F64Sub,
                W::LocalSet(t0),
                W::LocalGet(x),
                W::LocalGet(s),
                W::LocalGet(t0),
                W::F64Sub,
                W::F64Sub,
                W::LocalGet(y),
                W::LocalGet(t0),
                W::F64Sub,
                W::F64Add,
                c(0.0),
                W::F64Ne,
            ]);
            // (a single: the sum rounded again, inexact if it moved)
            out.push(W::LocalGet(s));
            result(&mut out, double, l, r);
            if !double {
                out.extend([W::LocalGet(r), W::LocalGet(s), W::F64Ne, W::I32Or]);
            }
            flag_if(&mut out, l, IXC);
            // (a tiny sum is exact; an infinity or a NaN goes to the reference)
            finite(&mut out, r);
            out.push(W::LocalSet(l.ok));
        }
        Bin::Mul | Bin::Nmul => {
            out.extend([W::LocalGet(x), W::LocalGet(y), W::F64Mul, W::LocalTee(s)]);
            result(&mut out, double, l, r);
            if double {
                // inexact: the product's error is not 0 (and neither operand is 0)
                product_exact(&mut out, x, y, s, [t0, t1, t2, t3]);
                out.extend([
                    W::I32Eqz,
                    W::LocalGet(x),
                    c(0.0),
                    W::F64Ne,
                    W::LocalGet(y),
                    c(0.0),
                    W::F64Ne,
                    W::I32And,
                    W::I32And,
                ]);
                flag_if(&mut out, l, IXC);
                // holds: finite, and either operand 0, or both well inside the format
                finite(&mut out, r);
                out.extend([W::LocalGet(x), c(0.0), W::F64Eq, W::LocalGet(y), c(0.0), W::F64Eq, W::I32Or]);
                within(&mut out, x, 2f64.powi(-484), 2f64.powi(500));
                within(&mut out, y, 2f64.powi(-484), 2f64.powi(500));
                out.extend([W::I32And, W::I32Or, W::I32And, W::LocalSet(l.ok)]);
            } else {
                // the double product of two singles is exact: inexact if rounding it to single moved it, tiny if it is
                // below the smallest normal (and not 0)
                out.extend([W::LocalGet(r), W::LocalGet(s), W::F64Ne, W::LocalTee(l.ok)]);
                flag_if(&mut out, l, IXC);
                out.extend([
                    W::LocalGet(l.ok),
                    W::LocalGet(s),
                    W::F64Abs,
                    c(2f64.powi(-126)),
                    W::F64Lt,
                    W::I32And,
                ]);
                flag_if(&mut out, l, UFC);
                finite(&mut out, r);
                out.push(W::LocalSet(l.ok));
            }
            if op == Bin::Nmul {
                out.extend([
                    W::LocalGet(l.r),
                    W::I64Const(if double { i64::MIN } else { 0x8000_0000 }),
                    W::I64Xor,
                    W::LocalSet(l.r),
                ]);
            }
        }
        Bin::Div => {
            out.extend([W::LocalGet(x), W::LocalGet(y), W::F64Div]);
            result(&mut out, double, l, r);
            if double {
                // exact if r * y is x: the product (as rounded) is x, and its error 0
                out.extend([W::LocalGet(r), W::LocalGet(y), W::F64Mul, W::LocalTee(s)]);
                out.extend([W::LocalGet(x), W::F64Eq]);
                product_exact(&mut out, r, y, s, [t0, t1, t2, t3]);
                out.extend([W::I32And, W::I32Eqz, W::LocalGet(x), c(0.0), W::F64Ne, W::I32And]);
                flag_if(&mut out, l, IXC);
                // holds: finite, and x 0 (y not), or both well inside the format
                finite(&mut out, r);
                out.extend([W::LocalGet(x), c(0.0), W::F64Eq, W::LocalGet(y), c(0.0), W::F64Ne, W::I32And]);
                within(&mut out, x, 2f64.powi(-240), 2f64.powi(240));
                within(&mut out, y, 2f64.powi(-240), 2f64.powi(240));
                out.extend([W::I32And, W::I32Or, W::I32And, W::LocalSet(l.ok)]);
            } else {
                // exact if r * y (exact in double) is x (0 divided by anything is exact)
                out.extend([
                    W::LocalGet(r),
                    W::LocalGet(y),
                    W::F64Mul,
                    W::LocalGet(x),
                    W::F64Ne,
                    W::LocalGet(x),
                    c(0.0),
                    W::F64Ne,
                    W::I32And,
                ]);
                flag_if(&mut out, l, IXC);
                // holds: the quotient and the divisor finite, and x 0, or the quotient not near the smallest normal
                // (tininess before rounding is decided by the reference there)
                finite(&mut out, r);
                finite(&mut out, y);
                out.extend([
                    W::I32And,
                    W::LocalGet(x),
                    c(0.0),
                    W::F64Eq,
                    W::LocalGet(r),
                    W::F64Abs,
                    c(2f64.powi(-125)),
                    W::F64Ge,
                    W::I32Or,
                    W::I32And,
                    W::LocalSet(l.ok),
                ]);
            }
        }
    }
    out
}

/// FSQRT of the operand in i64 local `a`: sets `l.r`, `l.flags`, `l.ok`.
pub fn sqrt(double: bool, a: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, _, r, t0, t1, t2, t3, s] = l.f;
    operand(&mut out, a, double);
    out.extend([W::LocalTee(x), W::F64Sqrt]);
    result(&mut out, double, l, r);
    out.extend([W::I32Const(0), W::LocalSet(l.flags)]);
    if double {
        out.extend([W::LocalGet(r), W::LocalGet(r), W::F64Mul, W::LocalTee(s), W::LocalGet(x), W::F64Eq]);
        product_exact(&mut out, r, r, s, [t0, t1, t2, t3]);
        out.extend([W::I32And, W::I32Eqz, W::LocalGet(x), c(0.0), W::F64Ne, W::I32And]);
        flag_if(&mut out, l, IXC);
        out.extend([W::LocalGet(x), c(0.0), W::F64Eq]);
        out.extend([
            W::LocalGet(x),
            c(2f64.powi(-960)),
            W::F64Ge,
            W::LocalGet(x),
            c(2f64.powi(1000)),
            W::F64Le,
            W::I32And,
            W::I32Or,
            W::LocalSet(l.ok),
        ]);
    } else {
        out.extend([W::LocalGet(r), W::LocalGet(r), W::F64Mul, W::LocalGet(x), W::F64Ne]);
        flag_if(&mut out, l, IXC);
        // (a negative operand gives a NaN: the reference; -0 and +0 give themselves)
        finite(&mut out, r);
        out.push(W::LocalSet(l.ok));
    }
    out
}

/// FCMP and FCMPE of the operands in i64 locals `a` and `b` (`zero`: with 0): NZCV (bits 31..28) into `l.r`; holds
/// unless either is a NaN (the reference: FCMP raises IOC for a signaling one, FCMPE for any).
pub fn compare(double: bool, a: u32, b: u32, zero: bool, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, y, ..] = l.f;
    operand(&mut out, a, double);
    out.push(W::LocalSet(x));
    if zero {
        out.extend([c(0.0), W::LocalSet(y)]);
    } else {
        operand(&mut out, b, double);
        out.push(W::LocalSet(y));
    }
    // equal 0110, less 1000, greater 0010
    out.extend([
        W::I64Const(0x6000_0000),
        W::I64Const(0x8000_0000),
        W::I64Const(0x2000_0000),
        W::LocalGet(x),
        W::LocalGet(y),
        W::F64Lt,
        W::Select,
        W::LocalGet(x),
        W::LocalGet(y),
        W::F64Eq,
        W::Select,
        W::LocalSet(l.r),
        W::I32Const(0),
        W::LocalSet(l.flags),
        W::LocalGet(x),
        W::LocalGet(x),
        W::F64Eq,
        W::LocalGet(y),
        W::LocalGet(y),
        W::F64Eq,
        W::I32And,
        W::LocalSet(l.ok),
    ]);
    out
}

/// FCVT between single and double precision (`to_double`) of the operand in i64 local `a`.
pub fn convert(to_double: bool, a: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, _, r, ..] = l.f;
    operand(&mut out, a, !to_double);
    out.extend([W::LocalTee(x)]);
    out.extend([W::I32Const(0), W::LocalSet(l.flags)]);
    if to_double {
        // exact; a NaN is quieted (and a signaling one raises IOC) by the reference
        out.extend([W::I64ReinterpretF64, W::LocalSet(l.r)]);
        out.extend([W::LocalGet(x), W::LocalGet(x), W::F64Eq, W::LocalSet(l.ok)]);
    } else {
        result(&mut out, false, l, r);
        out.extend([W::LocalGet(r), W::LocalGet(x), W::F64Ne]);
        flag_if(&mut out, l, IXC);
        // holds: finite, and 0 or at least the smallest normal single (no tininess)
        finite(&mut out, r);
        out.extend([
            W::LocalGet(x),
            c(0.0),
            W::F64Eq,
            W::LocalGet(x),
            W::F64Abs,
            c(2f64.powi(-126)),
            W::F64Ge,
            W::I32Or,
            W::I32And,
            W::LocalSet(l.ok),
        ]);
    }
    out
}

/// SCVTF and UCVTF of the integer in i64 local `a` (`wide`: a 64-bit register; else its low 32 bits) to double or
/// single precision: inexact if converting back does not give it.
pub fn from_int(double: bool, wide: bool, signed: bool, a: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    out.push(W::LocalGet(a));
    if !wide {
        out.extend([W::I32WrapI64, if signed { W::I64ExtendI32S } else { W::I64ExtendI32U }]);
    }
    // (every 32-bit integer is exact in either format but a single from a wide one; a 64-bit one through i64)
    let (conv, back, edge) = match (double, signed) {
        (true, true) => (W::F64ConvertI64S, W::I64TruncSatF64S, 2f64.powi(63)),
        (true, false) => (W::F64ConvertI64U, W::I64TruncSatF64U, 2f64.powi(64)),
        (false, true) => (W::F32ConvertI64S, W::I64TruncSatF32S, 2f64.powi(63)),
        (false, false) => (W::F32ConvertI64U, W::I64TruncSatF32U, 2f64.powi(64)),
    };
    let [x, ..] = l.f;
    let v = l.ok;
    // the integer (sign- or zero-extended) is kept in l.r while converting
    out.push(W::LocalSet(l.r));
    out.extend([W::LocalGet(l.r), conv.clone()]);
    if double {
        out.extend([W::LocalTee(x)]);
    } else {
        out.extend([W::F64PromoteF32, W::LocalTee(x), W::F32DemoteF64]);
    }
    // back to the integer: different, or the positive edge (rounded up from below it, where saturation would give the
    // integer back), inexact
    out.extend([back, W::LocalGet(l.r), W::I64Ne, W::LocalGet(x), c(edge), W::F64Eq, W::I32Or, W::LocalSet(v)]);
    out.extend([W::I32Const(0), W::LocalSet(l.flags), W::LocalGet(v)]);
    flag_if(&mut out, l, IXC);
    out.push(W::LocalGet(x));
    if double {
        out.push(W::I64ReinterpretF64);
    } else {
        out.extend([W::F32DemoteF64, W::I32ReinterpretF32, W::I64ExtendI32U]);
    }
    out.extend([W::LocalSet(l.r), W::I32Const(1), W::LocalSet(l.ok)]);
    out
}

/// FCVTZS and FCVTZU (towards zero) of the operand in i64 local `a` to a 64-bit or 32-bit integer (zero-extended):
/// holds unless it is a NaN or out of the integer's range (the reference: IOC); inexact if it has a fraction.
pub fn to_int(double: bool, wide: bool, signed: bool, a: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, ..] = l.f;
    operand(&mut out, a, double);
    out.push(W::LocalSet(x));
    let (lo, hi) = match (wide, signed) {
        (true, true) => (-(2f64.powi(63)), 2f64.powi(63)),
        (true, false) => (0.0, 2f64.powi(64)),
        (false, true) => (-(2f64.powi(31)), 2f64.powi(31)),
        (false, false) => (0.0, 2f64.powi(32)),
    };
    // in range: trunc(x) >= lo and trunc(x) < hi (a NaN compares false)
    out.extend([
        W::LocalGet(x),
        W::F64Trunc,
        c(lo),
        W::F64Ge,
        W::LocalGet(x),
        W::F64Trunc,
        c(hi),
        W::F64Lt,
        W::I32And,
        W::LocalSet(l.ok),
        W::LocalGet(x),
        if signed { W::I64TruncSatF64S } else { W::I64TruncSatF64U },
    ]);
    if !wide {
        out.extend([W::I64Const(0xffff_ffff), W::I64And]);
    }
    out.extend([
        W::LocalSet(l.r),
        W::I32Const(0),
        W::LocalSet(l.flags),
        W::LocalGet(x),
        W::F64Trunc,
        W::LocalGet(x),
        W::F64Ne,
    ]);
    flag_if(&mut out, l, IXC);
    out
}

/// How FRINT rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// to nearest, ties to even (FRINTN; FRINTI and FRINTX with FPCR's default mode)
    Nearest,
    /// towards plus infinity (FRINTP), minus infinity (FRINTM), zero (FRINTZ)
    Up,
    Down,
    Zero,
    /// to nearest, ties away from zero (FRINTA)
    Away,
}

/// FRINTN, FRINTP, FRINTM, FRINTZ, FRINTA, FRINTI, FRINTX (`exact`: inexact if it changed) of the operand in i64
/// local `a`: the result is an integer the format holds, so computing in double is exact; holds unless it is a NaN.
pub fn round(double: bool, mode: Round, exact: bool, a: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, _, r, t, ..] = l.f;
    operand(&mut out, a, double);
    out.push(W::LocalSet(x));
    match mode {
        Round::Nearest => out.extend([W::LocalGet(x), W::F64Nearest]),
        Round::Up => out.extend([W::LocalGet(x), W::F64Ceil]),
        Round::Down => out.extend([W::LocalGet(x), W::F64Floor]),
        Round::Zero => out.extend([W::LocalGet(x), W::F64Trunc]),
        Round::Away => {
            // trunc(x), and one more away from zero if the part cut off is at least a half
            out.extend([
                W::LocalGet(x),
                W::F64Trunc,
                W::LocalTee(t),
                W::LocalGet(t),
                c(1.0),
                W::LocalGet(x),
                W::F64Copysign,
                W::F64Add,
                W::LocalGet(x),
                W::LocalGet(t),
                W::F64Sub,
                W::F64Abs,
                c(0.5),
                W::F64Lt,
                W::Select,
            ]);
        }
    }
    result(&mut out, double, l, r);
    out.extend([W::I32Const(0), W::LocalSet(l.flags)]);
    if exact {
        out.extend([W::LocalGet(r), W::LocalGet(x), W::F64Ne]);
        flag_if(&mut out, l, IXC);
    }
    out.extend([W::LocalGet(x), W::LocalGet(x), W::F64Eq, W::LocalSet(l.ok)]);
    out
}

/// FMADD, FMSUB, FNMADD, FNMSUB: `addend` + `n` * `m` with one rounding, the operands' bits in i64 locals and each
/// negated as asked. Where the product is exact (always for single precision, computed in double; for double
/// precision when Dekker's split says so, the operands well inside the format) the fused result is the sum's
/// rounding: for single precision it holds if the sum is exact in double (then rounding it once to single is the
/// fused rounding), for double precision always (its inexactness by TwoSum). Elsewhere the reference.
pub fn mul_add(double: bool, neg_n: bool, neg_a: bool, n: u32, m: u32, addend: u32, l: Locals) -> Vec<W<'static>> {
    let mut out = Vec::new();
    let [x, y, r, t0, t1, t2, t3, s] = l.f;
    let z = r;
    operand(&mut out, n, double);
    if neg_n {
        out.push(W::F64Neg);
    }
    out.push(W::LocalSet(x));
    operand(&mut out, m, double);
    out.push(W::LocalSet(y));
    out.extend([W::I32Const(0), W::LocalSet(l.flags)]);
    // the product, exact or checked so; then the sum's error by TwoSum (into t0) with the addend in `z`
    out.extend([W::LocalGet(x), W::LocalGet(y), W::F64Mul, W::LocalSet(s)]);
    if double {
        product_exact(&mut out, x, y, s, [t0, t1, t2, t3]);
        out.extend([W::LocalGet(x), c(0.0), W::F64Eq, W::LocalGet(y), c(0.0), W::F64Eq, W::I32Or]);
        within(&mut out, x, 2f64.powi(-484), 2f64.powi(500));
        within(&mut out, y, 2f64.powi(-484), 2f64.powi(500));
        out.extend([W::I32And, W::I32Or, W::I32And, W::LocalSet(l.ok)]);
    } else {
        out.extend([W::I32Const(1), W::LocalSet(l.ok)]);
    }
    operand(&mut out, addend, double);
    if neg_a {
        out.push(W::F64Neg);
    }
    out.push(W::LocalSet(z));
    // x := p + z; error e = (p - (x - bb)) + (z - bb), bb = x - p
    out.extend([
        W::LocalGet(s),
        W::LocalGet(z),
        W::F64Add,
        W::LocalTee(x),
        W::LocalGet(s),
        W::F64Sub,
        W::LocalSet(t0),
        W::LocalGet(s),
        W::LocalGet(x),
        W::LocalGet(t0),
        W::F64Sub,
        W::F64Sub,
        W::LocalGet(z),
        W::LocalGet(t0),
        W::F64Sub,
        W::F64Add,
        c(0.0),
        W::F64Ne,
        W::I64ExtendI32U,
        W::LocalSet(l.r),
    ]);
    // (`l.r` holds the error's being non-zero for a moment; then the result)
    if double {
        out.extend([W::LocalGet(l.r), W::I32WrapI64]);
        flag_if(&mut out, l, IXC);
        out.push(W::LocalGet(x));
        result(&mut out, true, l, r);
    } else {
        // Rounding the double sum to single is the fused rounding if the sum is exact, or else not exactly midway
        // between two singles (rounding is monotonic and the midpoints are doubles: the exact value and the sum are
        // on the same side of every midpoint), with the sum above the smallest normal single (tininess is the exact
        // value's)
        out.extend([
            W::LocalGet(l.r),
            W::I64Eqz,
            W::LocalGet(x),
            W::F64Abs,
            c(2f64.powi(-126)),
            W::F64Gt,
            W::LocalGet(x),
            W::I64ReinterpretF64,
            W::I64Const(0x1fff_ffff),
            W::I64And,
            W::I64Const(0x1000_0000),
            W::I64Ne,
            W::I32And,
            W::I32Or,
            W::LocalGet(l.ok),
            W::I32And,
            W::LocalSet(l.ok),
            // (inexact: the sum was, or rounding it moved it)
            W::LocalGet(l.r),
            W::I32WrapI64,
            W::LocalSet(l.flags),
        ]);
        out.push(W::LocalGet(x));
        result(&mut out, false, l, r);
        out.extend([W::LocalGet(r), W::LocalGet(x), W::F64Ne, W::LocalGet(l.flags), W::I32Or, W::LocalSet(l.flags)]);
        out.extend([W::LocalGet(l.flags), W::I32Const(IXC), W::I32Mul, W::LocalSet(l.flags)]);
        // underflow: an exact sum below the smallest normal, rounded
        out.extend([
            W::LocalGet(r),
            W::LocalGet(x),
            W::F64Ne,
            W::LocalGet(x),
            W::F64Abs,
            c(2f64.powi(-126)),
            W::F64Lt,
            W::I32And,
        ]);
        flag_if(&mut out, l, UFC);
    }
    finite(&mut out, r);
    out.extend([W::LocalGet(l.ok), W::I32And, W::LocalSet(l.ok)]);
    out
}
