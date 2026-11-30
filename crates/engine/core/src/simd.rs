//! The SIMD and floating-point building blocks of translated code, for every instruction set: wasm's lane operations
//! chosen by operation and element size, the widening, narrowing and widening-multiply forms, byte shuffles built
//! from where each element comes from, splatted constants; and the error-free checks of a floating-point result's
//! exactness (TwoSum, Dekker's split), for instruction sets that keep floating-point flags. What an instruction means
//! (which operations it has, its NaN rules, its flags, its element order) is the instruction set's; it is made of
//! these.

use wasm_encoder::Instruction as W;

/// The size of a vector's elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lanes {
    I8,
    I16,
    I32,
    I64,
}

impl Lanes {
    /// From the element's size in bytes (1, 2, 4, 8).
    pub fn of_bytes(bytes: usize) -> Lanes {
        match bytes {
            1 => Lanes::I8,
            2 => Lanes::I16,
            4 => Lanes::I32,
            _ => Lanes::I64,
        }
    }
    /// From the log2 of the element's size in bytes (0..=3: an instruction set's `size` field).
    pub fn of_log2(size: u32) -> Lanes {
        Lanes::of_bytes(1 << size)
    }
    pub fn bytes(self) -> usize {
        match self {
            Lanes::I8 => 1,
            Lanes::I16 => 2,
            Lanes::I32 => 4,
            Lanes::I64 => 8,
        }
    }
}

/// An integer lane operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Int {
    Add,
    Sub,
    AddSatS,
    AddSatU,
    SubSatS,
    SubSatU,
    Mul,
    MinS,
    MinU,
    MaxS,
    MaxU,
    AvgrU,
    Eq,
    Ne,
    GtS,
    GtU,
    GeS,
    GeU,
    LtS,
    LtU,
    LeS,
    LeU,
    Abs,
    Neg,
    /// shifts by the i32 on the stack (wasm takes it modulo the lane's bits)
    Shl,
    ShrS,
    ShrU,
    Popcnt,
}

/// The wasm instruction of `op` on lanes of `l`; None: wasm has no such form (the instruction set makes it of others).
pub fn int(op: Int, l: Lanes) -> Option<W<'static>> {
    use Int::*;
    use Lanes::*;
    Some(match (op, l) {
        (Add, I8) => W::I8x16Add,
        (Add, I16) => W::I16x8Add,
        (Add, I32) => W::I32x4Add,
        (Add, I64) => W::I64x2Add,
        (Sub, I8) => W::I8x16Sub,
        (Sub, I16) => W::I16x8Sub,
        (Sub, I32) => W::I32x4Sub,
        (Sub, I64) => W::I64x2Sub,
        (AddSatS, I8) => W::I8x16AddSatS,
        (AddSatS, I16) => W::I16x8AddSatS,
        (AddSatU, I8) => W::I8x16AddSatU,
        (AddSatU, I16) => W::I16x8AddSatU,
        (SubSatS, I8) => W::I8x16SubSatS,
        (SubSatS, I16) => W::I16x8SubSatS,
        (SubSatU, I8) => W::I8x16SubSatU,
        (SubSatU, I16) => W::I16x8SubSatU,
        (Mul, I16) => W::I16x8Mul,
        (Mul, I32) => W::I32x4Mul,
        (Mul, I64) => W::I64x2Mul,
        (MinS, I8) => W::I8x16MinS,
        (MinS, I16) => W::I16x8MinS,
        (MinS, I32) => W::I32x4MinS,
        (MinU, I8) => W::I8x16MinU,
        (MinU, I16) => W::I16x8MinU,
        (MinU, I32) => W::I32x4MinU,
        (MaxS, I8) => W::I8x16MaxS,
        (MaxS, I16) => W::I16x8MaxS,
        (MaxS, I32) => W::I32x4MaxS,
        (MaxU, I8) => W::I8x16MaxU,
        (MaxU, I16) => W::I16x8MaxU,
        (MaxU, I32) => W::I32x4MaxU,
        (AvgrU, I8) => W::I8x16AvgrU,
        (AvgrU, I16) => W::I16x8AvgrU,
        (Eq, I8) => W::I8x16Eq,
        (Eq, I16) => W::I16x8Eq,
        (Eq, I32) => W::I32x4Eq,
        (Eq, I64) => W::I64x2Eq,
        (Ne, I8) => W::I8x16Ne,
        (Ne, I16) => W::I16x8Ne,
        (Ne, I32) => W::I32x4Ne,
        (Ne, I64) => W::I64x2Ne,
        (GtS, I8) => W::I8x16GtS,
        (GtS, I16) => W::I16x8GtS,
        (GtS, I32) => W::I32x4GtS,
        (GtS, I64) => W::I64x2GtS,
        (GtU, I8) => W::I8x16GtU,
        (GtU, I16) => W::I16x8GtU,
        (GtU, I32) => W::I32x4GtU,
        (GeS, I8) => W::I8x16GeS,
        (GeS, I16) => W::I16x8GeS,
        (GeS, I32) => W::I32x4GeS,
        (GeS, I64) => W::I64x2GeS,
        (GeU, I8) => W::I8x16GeU,
        (GeU, I16) => W::I16x8GeU,
        (GeU, I32) => W::I32x4GeU,
        (LtS, I8) => W::I8x16LtS,
        (LtS, I16) => W::I16x8LtS,
        (LtS, I32) => W::I32x4LtS,
        (LtS, I64) => W::I64x2LtS,
        (LtU, I8) => W::I8x16LtU,
        (LtU, I16) => W::I16x8LtU,
        (LtU, I32) => W::I32x4LtU,
        (LeS, I8) => W::I8x16LeS,
        (LeS, I16) => W::I16x8LeS,
        (LeS, I32) => W::I32x4LeS,
        (LeS, I64) => W::I64x2LeS,
        (LeU, I8) => W::I8x16LeU,
        (LeU, I16) => W::I16x8LeU,
        (LeU, I32) => W::I32x4LeU,
        (Abs, I8) => W::I8x16Abs,
        (Abs, I16) => W::I16x8Abs,
        (Abs, I32) => W::I32x4Abs,
        (Abs, I64) => W::I64x2Abs,
        (Neg, I8) => W::I8x16Neg,
        (Neg, I16) => W::I16x8Neg,
        (Neg, I32) => W::I32x4Neg,
        (Neg, I64) => W::I64x2Neg,
        (Shl, I8) => W::I8x16Shl,
        (Shl, I16) => W::I16x8Shl,
        (Shl, I32) => W::I32x4Shl,
        (Shl, I64) => W::I64x2Shl,
        (ShrS, I8) => W::I8x16ShrS,
        (ShrS, I16) => W::I16x8ShrS,
        (ShrS, I32) => W::I32x4ShrS,
        (ShrS, I64) => W::I64x2ShrS,
        (ShrU, I8) => W::I8x16ShrU,
        (ShrU, I16) => W::I16x8ShrU,
        (ShrU, I32) => W::I32x4ShrU,
        (ShrU, I64) => W::I64x2ShrU,
        (Popcnt, I8) => W::I8x16Popcnt,
        _ => return None,
    })
}

/// A floating-point lane operation (f32x4, f64x2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Sqrt,
    Abs,
    Neg,
    Nearest,
    Floor,
    Ceil,
    Trunc,
}

/// The wasm instruction of `op` on f64 lanes (`double`) or f32 lanes.
pub fn float(op: Float, double: bool) -> W<'static> {
    use Float::*;
    match (op, double) {
        (Add, true) => W::F64x2Add,
        (Sub, true) => W::F64x2Sub,
        (Mul, true) => W::F64x2Mul,
        (Div, true) => W::F64x2Div,
        (Min, true) => W::F64x2Min,
        (Max, true) => W::F64x2Max,
        (Eq, true) => W::F64x2Eq,
        (Ne, true) => W::F64x2Ne,
        (Lt, true) => W::F64x2Lt,
        (Le, true) => W::F64x2Le,
        (Gt, true) => W::F64x2Gt,
        (Ge, true) => W::F64x2Ge,
        (Sqrt, true) => W::F64x2Sqrt,
        (Abs, true) => W::F64x2Abs,
        (Neg, true) => W::F64x2Neg,
        (Nearest, true) => W::F64x2Nearest,
        (Floor, true) => W::F64x2Floor,
        (Ceil, true) => W::F64x2Ceil,
        (Trunc, true) => W::F64x2Trunc,
        (Add, false) => W::F32x4Add,
        (Sub, false) => W::F32x4Sub,
        (Mul, false) => W::F32x4Mul,
        (Div, false) => W::F32x4Div,
        (Min, false) => W::F32x4Min,
        (Max, false) => W::F32x4Max,
        (Eq, false) => W::F32x4Eq,
        (Ne, false) => W::F32x4Ne,
        (Lt, false) => W::F32x4Lt,
        (Le, false) => W::F32x4Le,
        (Gt, false) => W::F32x4Gt,
        (Ge, false) => W::F32x4Ge,
        (Sqrt, false) => W::F32x4Sqrt,
        (Abs, false) => W::F32x4Abs,
        (Neg, false) => W::F32x4Neg,
        (Nearest, false) => W::F32x4Nearest,
        (Floor, false) => W::F32x4Floor,
        (Ceil, false) => W::F32x4Ceil,
        (Trunc, false) => W::F32x4Trunc,
    }
}

/// The low (or the `high`) half's elements of `from` widened to the next size, signed or not.
pub fn extend(from: Lanes, signed: bool, high: bool) -> W<'static> {
    use Lanes::*;
    match (from, signed, high) {
        (I8, true, false) => W::I16x8ExtendLowI8x16S,
        (I8, true, true) => W::I16x8ExtendHighI8x16S,
        (I8, false, false) => W::I16x8ExtendLowI8x16U,
        (I8, false, true) => W::I16x8ExtendHighI8x16U,
        (I16, true, false) => W::I32x4ExtendLowI16x8S,
        (I16, true, true) => W::I32x4ExtendHighI16x8S,
        (I16, false, false) => W::I32x4ExtendLowI16x8U,
        (I16, false, true) => W::I32x4ExtendHighI16x8U,
        (_, true, false) => W::I64x2ExtendLowI32x4S,
        (_, true, true) => W::I64x2ExtendHighI32x4S,
        (_, false, false) => W::I64x2ExtendLowI32x4U,
        (_, false, true) => W::I64x2ExtendHighI32x4U,
    }
}

/// The products of the low (or the `high`) half's elements of `from`, at twice their size, signed or not.
pub fn ext_mul(from: Lanes, signed: bool, high: bool) -> W<'static> {
    use Lanes::*;
    match (from, signed, high) {
        (I8, true, false) => W::I16x8ExtMulLowI8x16S,
        (I8, true, true) => W::I16x8ExtMulHighI8x16S,
        (I8, false, false) => W::I16x8ExtMulLowI8x16U,
        (I8, false, true) => W::I16x8ExtMulHighI8x16U,
        (I16, true, false) => W::I32x4ExtMulLowI16x8S,
        (I16, true, true) => W::I32x4ExtMulHighI16x8S,
        (I16, false, false) => W::I32x4ExtMulLowI16x8U,
        (I16, false, true) => W::I32x4ExtMulHighI16x8U,
        (_, true, false) => W::I64x2ExtMulLowI32x4S,
        (_, true, true) => W::I64x2ExtMulHighI32x4S,
        (_, false, false) => W::I64x2ExtMulLowI32x4U,
        (_, false, true) => W::I64x2ExtMulHighI32x4U,
    }
}

/// Two vectors of `from` (16 or 32 bits) narrowed with saturation to half the size, the result signed or not.
pub fn narrow(from: Lanes, signed: bool) -> W<'static> {
    match (from, signed) {
        (Lanes::I16, true) => W::I8x16NarrowI16x8S,
        (Lanes::I16, false) => W::I8x16NarrowI16x8U,
        (_, true) => W::I16x8NarrowI32x4S,
        (_, false) => W::I16x8NarrowI32x4U,
    }
}

/// A v128 constant of `v` in each 32-bit lane.
pub fn splat32(v: u32) -> W<'static> {
    W::V128Const(i128::from_le_bytes(
        [v.to_le_bytes(); 4].concat().try_into().unwrap(),
    ))
}

/// A v128 constant of `v` in each 64-bit lane.
pub fn splat64(v: u64) -> W<'static> {
    W::V128Const(((v as u128) | (v as u128) << 64) as i128)
}

/// The high 64 bits of the v128 on the stack zeroed.
pub fn low_half(out: &mut Vec<W<'static>>) {
    out.extend([W::V128Const(u64::MAX as i128), W::V128And]);
}

/// The lanes of an `i8x16.shuffle` of two vectors whose result's element `k` (of `bytes` bytes) is element `f(k)` of
/// the pair (0.. the first's, `16 / bytes`.. the second's).
pub fn elements(bytes: usize, f: impl Fn(usize) -> usize) -> [u8; 16] {
    std::array::from_fn(|b| (f(b / bytes) * bytes + b % bytes) as u8)
}

/// Error-free checks of a floating-point result, for instruction sets that keep floating-point flags: on f64 locals.
pub mod exact {
    use wasm_encoder::Instruction as W;

    pub fn c(v: f64) -> W<'static> {
        W::F64Const(v.into())
    }

    /// Whether the f64 in local `x` is finite (an i32 on the stack): x - x is 0, not a NaN.
    pub fn finite(out: &mut Vec<W<'static>>, x: u32) {
        out.extend([W::LocalGet(x), W::LocalGet(x), W::F64Sub, c(0.0), W::F64Eq]);
    }

    /// Whether |x| (local) is in [lo, hi] (an i32 on the stack).
    pub fn within(out: &mut Vec<W<'static>>, x: u32, lo: f64, hi: f64) {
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
    pub fn split(out: &mut Vec<W<'static>>, x: u32, hi: u32, lo: u32) {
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

    /// Whether x * y, rounded, is p and exact (an i32 on the stack): the error of the rounded product (in locals `x`,
    /// `y`, `p` = x * y as rounded) is 0, by Dekker's split (error-free while nothing overflows or underflows). Uses
    /// `t[0..4]`.
    pub fn product(out: &mut Vec<W<'static>>, x: u32, y: u32, p: u32, t: [u32; 4]) {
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

    /// A flag (on the stack: the condition, an i32 of 0 or 1) added to the i32 local `flags` as `flag`.
    pub fn flag_if(out: &mut Vec<W<'static>>, flags: u32, flag: i32) {
        out.extend([
            W::I32Const(flag),
            W::I32Mul,
            W::LocalGet(flags),
            W::I32Or,
            W::LocalSet(flags),
        ]);
    }
}
