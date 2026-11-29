//! The executing backend: `Ops` performed at once on an `ArchState` and the guest memory. This is the reference
//! meaning of an instruction; it keeps nothing between instructions and the flags are always materialized.

use crate::arch::rflags::{CF, DF, OF, PF, SF, ZF};
use crate::arch::{ArchState, seg};
use crate::effect::Exception;
use crate::flags::{FlagKind, mask, materialize};
use crate::linmem::LinearMem;
use crate::ops::{Bin, Cmp, Cond, FOp, Helper, Ops, RepCond, Un, VImm, VOp};

/// The interpreter on one instruction. After a fault, the rest of the instruction's semantics still runs, but no
/// register, flag or memory write takes effect: together with the ordering rule of the semantics (every access that can
/// fault comes before any register or flag write), the bank keeps the state before the instruction.
pub struct Exec<'a, M: LinearMem> {
    pub st: &'a mut ArchState,
    pub mem: &'a mut M,
    pub fault: Option<Exception>,
    pub out: [u64; 4],
    /// what the system instructions changed that an engine may have cached something about
    pub effects: Vec<crate::effect::SysEffect>,
    /// The instruction is locked (LOCK prefix, or XCHG with memory): its store is made only if the memory still
    /// holds what its load read.
    pub locked: Option<Locked>,
    /// A repeated string instruction stopped before its count ran out (see [`REP_SLICE`]): the instruction is
    /// executed again from the state it has reached.
    pub again: bool,
    /// Code that is not 64-bit: the linear address of the instruction's memory operand, computed and checked by
    /// `legacy.rs` (the semantics use it instead of computing one).
    pub legacy_ea: Option<u64>,
}

/// The most iterations of a repeated string instruction that one execution performs. The instruction can be
/// interrupted between iterations (RCX, RSI and RDI say how far it is, RIP still points at it), and it has to be:
/// a guest that clears hundreds of megabytes with one `rep stos` would otherwise take no interrupt for seconds.
pub const REP_SLICE: u64 = 4096;

/// The memory operand of a locked instruction.
#[derive(Clone, Copy, Debug, Default)]
pub struct Locked {
    /// (address, size, value) of what the instruction read
    pub read: Option<(u64, u32, u64)>,
    /// the store found other bytes: the instruction is to be executed again from unchanged state
    pub interfered: bool,
}

impl<'a, M: LinearMem> Exec<'a, M> {
    pub fn new(st: &'a mut ArchState, mem: &'a mut M) -> Self {
        Exec {
            st,
            mem,
            fault: None,
            out: [0; 4],
            effects: Vec::new(),
            locked: None,
            again: false,
            legacy_ea: None,
        }
    }
}

/// x87 memory accesses through the guest memory, keeping the fault
struct X87Wrap<'b, M: LinearMem> {
    m: &'b mut M,
    st: &'b ArchState,
    fault: Option<Exception>,
}
impl<'b, M: LinearMem> crate::x87::X87Mem for X87Wrap<'b, M> {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool {
        match self.m.read(self.st, addr, buf, false) {
            Ok(()) => true,
            Err(f) => {
                self.fault = Some(f);
                false
            }
        }
    }
    fn write(&mut self, addr: u64, buf: &[u8]) -> bool {
        match self.m.write(self.st, addr, buf, false) {
            Ok(()) => true,
            Err(f) => {
                self.fault = Some(f);
                false
            }
        }
    }
}

#[inline]
fn bytes_of(x: [u64; 2]) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&x[0].to_le_bytes());
    b[8..].copy_from_slice(&x[1].to_le_bytes());
    b
}
#[inline]
fn of_bytes(b: [u8; 16]) -> [u64; 2] {
    [
        u64::from_le_bytes(b[..8].try_into().unwrap()),
        u64::from_le_bytes(b[8..].try_into().unwrap()),
    ]
}
fn lanes<const N: usize>(x: [u64; 2]) -> [u64; N] {
    // N lanes of 128/N bits
    let b = bytes_of(x);
    let w = 16 / N;
    let mut r = [0u64; N];
    for (k, item) in r.iter_mut().enumerate() {
        let mut v = 0u64;
        for j in 0..w {
            v |= (b[k * w + j] as u64) << (8 * j);
        }
        *item = v;
    }
    r
}
fn from_lanes<const N: usize>(l: [u64; N]) -> [u64; 2] {
    let w = 16 / N;
    let mut b = [0u8; 16];
    for (k, v) in l.iter().enumerate() {
        for j in 0..w {
            b[k * w + j] = (v >> (8 * j)) as u8;
        }
    }
    of_bytes(b)
}
fn map2<const N: usize>(a: [u64; 2], b: [u64; 2], f: impl Fn(u64, u64) -> u64) -> [u64; 2] {
    let (x, y) = (lanes::<N>(a), lanes::<N>(b));
    let mut r = [0u64; N];
    for k in 0..N {
        r[k] = f(x[k], y[k]);
    }
    from_lanes::<N>(r)
}
fn sx(v: u64, bits: u32) -> i64 {
    ((v << (64 - bits)) as i64) >> (64 - bits)
}

pub fn f64_cmp_code(a: f64, b: f64) -> u64 {
    if a.is_nan() || b.is_nan() {
        4
    } else if a < b {
        1
    } else if a == b {
        2
    } else {
        0
    }
}

/// x86 SSE NaN propagation: the first operand's NaN (quieted) if it is one, else the second's
fn nan2_f64(a: u64, b: u64) -> Option<u64> {
    let nan = |v: u64| {
        v & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000 && v & 0x000f_ffff_ffff_ffff != 0
    };
    if nan(a) {
        Some(a | 0x0008_0000_0000_0000)
    } else if nan(b) {
        Some(b | 0x0008_0000_0000_0000)
    } else {
        None
    }
}
fn nan2_f32(a: u64, b: u64) -> Option<u64> {
    let (a, b) = (a as u32, b as u32);
    let nan = |v: u32| v & 0x7f80_0000 == 0x7f80_0000 && v & 0x007f_ffff != 0;
    if nan(a) {
        Some((a | 0x0040_0000) as u64)
    } else if nan(b) {
        Some((b | 0x0040_0000) as u64)
    } else {
        None
    }
}

pub fn fop_eval(op: FOp, a: u64, b: u64) -> u64 {
    let (da, db) = (f64::from_bits(a), f64::from_bits(b));
    let (sa, sb) = (f32::from_bits(a as u32), f32::from_bits(b as u32));
    let f32r = |v: f32| v.to_bits() as u64;
    match op {
        FOp::AddF64 | FOp::SubF64 | FOp::MulF64 | FOp::DivF64 if nan2_f64(a, b).is_some() => {
            nan2_f64(a, b).unwrap()
        }
        FOp::AddF32 | FOp::SubF32 | FOp::MulF32 | FOp::DivF32 if nan2_f32(a, b).is_some() => {
            nan2_f32(a, b).unwrap()
        }
        FOp::AddF64 => (da + db).to_bits(),
        FOp::SubF64 => (da - db).to_bits(),
        FOp::MulF64 => (da * db).to_bits(),
        FOp::DivF64 => (da / db).to_bits(),
        FOp::MinF64 => {
            if da < db {
                a
            } else {
                b
            }
        }
        FOp::MaxF64 => {
            if da > db {
                a
            } else {
                b
            }
        }
        FOp::SqrtF64 => db.sqrt().to_bits(),
        FOp::AddF32 => f32r(sa + sb),
        FOp::SubF32 => f32r(sa - sb),
        FOp::MulF32 => f32r(sa * sb),
        FOp::DivF32 => f32r(sa / sb),
        FOp::MinF32 => {
            if sa < sb {
                a & 0xffff_ffff
            } else {
                b & 0xffff_ffff
            }
        }
        FOp::MaxF32 => {
            if sa > sb {
                a & 0xffff_ffff
            } else {
                b & 0xffff_ffff
            }
        }
        FOp::SqrtF32 => f32r(sb.sqrt()),
        FOp::I64ToF64 => (a as i64 as f64).to_bits(),
        FOp::I32ToF64 => (a as i32 as f64).to_bits(),
        FOp::I64ToF32 => f32r(a as i64 as f32),
        FOp::I32ToF32 => f32r(a as i32 as f32),
        FOp::F32ToF64 => (sa as f64).to_bits(),
        FOp::F64ToF32 => f32r(da as f32),
        FOp::F64ToI64Trunc => {
            if da.is_nan() || da >= 9.223372036854775807e18 || da < -9.223372036854775808e18 {
                1 << 63
            } else {
                da.trunc() as i64 as u64
            }
        }
        FOp::F64ToI32Trunc => {
            if da.is_nan() || da >= 2147483648.0 || da <= -2147483649.0 {
                0x8000_0000
            } else {
                da.trunc() as i32 as u32 as u64
            }
        }
        FOp::F32ToI64Trunc => {
            let d = sa as f64;
            fop_eval(FOp::F64ToI64Trunc, d.to_bits(), 0)
        }
        FOp::F32ToI32Trunc => {
            let d = sa as f64;
            fop_eval(FOp::F64ToI32Trunc, d.to_bits(), 0)
        }
        FOp::F64ToI64Round => {
            let r = da.round_ties_even();
            fop_eval(FOp::F64ToI64Trunc, r.to_bits(), 0)
        }
        FOp::F64ToI32Round => {
            let r = da.round_ties_even();
            fop_eval(FOp::F64ToI32Trunc, r.to_bits(), 0)
        }
        FOp::CmpFlagsF64 => match f64_cmp_code(da, db) {
            4 => ZF | PF | CF,
            1 => CF,
            2 => ZF,
            _ => 0,
        },
        FOp::CmpFlagsF32 => match f64_cmp_code(sa as f64, sb as f64) {
            4 => ZF | PF | CF,
            1 => CF,
            2 => ZF,
            _ => 0,
        },
        FOp::CmpPredF64 => f64_cmp_code(da, db),
        FOp::CmpPredF32 => f64_cmp_code(sa as f64, sb as f64),
        FOp::Crc32(n) => {
            // CRC-32C (Castagnoli), bit-reflected, without the inversions before and after
            let mut c = a as u32;
            for k in 0..n as u32 {
                c ^= (b >> (8 * k)) as u8 as u32;
                for _ in 0..8 {
                    c = (c >> 1) ^ (0x82f6_3b78 & (c & 1).wrapping_neg());
                }
            }
            c as u64
        }
    }
}

/// cmpps / cmpss predicates (imm8 & 7) on the code of f64_cmp_code (1 less, 2 equal, 4 unordered, 0 greater)
pub fn cmp_pred(p: u8, code: u64) -> bool {
    let (lt, eq, un) = (code == 1, code == 2, code == 4);
    match p & 7 {
        0 => eq,
        1 => lt,
        2 => lt || eq,
        3 => un,
        4 => !eq,
        5 => !lt,
        6 => !(lt || eq),
        _ => !un,
    }
}

/// rcpps on one lane: 1 / x correctly rounded (the processor's 12-bit approximation is model-specific); zero and
/// denormal inputs give infinity with the sign, denormal results become zero with the sign, NaN is quieted
pub fn rcp32(y: u32) -> u32 {
    let v = f32::from_bits(y);
    if v.is_nan() {
        return y | 0x0040_0000;
    }
    if v.abs() < f32::MIN_POSITIVE {
        return (y & 0x8000_0000) | 0x7f80_0000;
    }
    let r = 1.0f32 / v;
    if r.abs() < f32::MIN_POSITIVE {
        return r.to_bits() & 0x8000_0000;
    }
    r.to_bits()
}

/// rsqrtps on one lane: 1 / sqrt(x) (two correctly rounded steps, as the translated code computes it)
pub fn rsqrt32(y: u32) -> u32 {
    let v = f32::from_bits(y);
    if v.is_nan() {
        return y | 0x0040_0000;
    }
    if v.abs() < f32::MIN_POSITIVE {
        return (y & 0x8000_0000) | 0x7f80_0000;
    }
    if v < 0.0 {
        return 0xffc0_0000;
    }
    (1.0f32 / v.sqrt()).to_bits()
}

pub fn vop_eval(op: VOp, a: [u64; 2], b: [u64; 2]) -> [u64; 2] {
    use VOp::*;
    let m8 = |f: fn(u8, u8) -> u8| map2::<16>(a, b, move |x, y| f(x as u8, y as u8) as u64);
    let m16 = |f: fn(u16, u16) -> u16| map2::<8>(a, b, move |x, y| f(x as u16, y as u16) as u64);
    let m32 = |f: fn(u32, u32) -> u32| map2::<4>(a, b, move |x, y| f(x as u32, y as u32) as u64);
    match op {
        And => [a[0] & b[0], a[1] & b[1]],
        Or => [a[0] | b[0], a[1] | b[1]],
        Xor => [a[0] ^ b[0], a[1] ^ b[1]],
        AndNot => [!a[0] & b[0], !a[1] & b[1]],
        Add8 => m8(|x, y| x.wrapping_add(y)),
        Add16 => m16(|x, y| x.wrapping_add(y)),
        Add32 => m32(|x, y| x.wrapping_add(y)),
        Add64 => [a[0].wrapping_add(b[0]), a[1].wrapping_add(b[1])],
        Sub8 => m8(|x, y| x.wrapping_sub(y)),
        Sub16 => m16(|x, y| x.wrapping_sub(y)),
        Sub32 => m32(|x, y| x.wrapping_sub(y)),
        Sub64 => [a[0].wrapping_sub(b[0]), a[1].wrapping_sub(b[1])],
        Eq8 => m8(|x, y| if x == y { 0xff } else { 0 }),
        Eq16 => m16(|x, y| if x == y { 0xffff } else { 0 }),
        Eq32 => m32(|x, y| if x == y { 0xffff_ffff } else { 0 }),
        Gt8S => m8(|x, y| if (x as i8) > (y as i8) { 0xff } else { 0 }),
        Gt16S => m16(|x, y| if (x as i16) > (y as i16) { 0xffff } else { 0 }),
        Gt32S => m32(|x, y| {
            if (x as i32) > (y as i32) {
                0xffff_ffff
            } else {
                0
            }
        }),
        MinU8 => m8(|x, y| x.min(y)),
        MaxU8 => m8(|x, y| x.max(y)),
        SubSatU8 => m8(|x, y| x.saturating_sub(y)),
        SubSatU16 => m16(|x, y| x.saturating_sub(y)),
        AddSatU8 => m8(|x, y| x.saturating_add(y)),
        AddSatU16 => m16(|x, y| x.saturating_add(y)),
        MulLo16 => m16(|x, y| x.wrapping_mul(y)),
        MulLo32 => m32(|x, y| x.wrapping_mul(y)),
        MulU32x2 => [
            (a[0] & 0xffff_ffff) * (b[0] & 0xffff_ffff),
            (a[1] & 0xffff_ffff) * (b[1] & 0xffff_ffff),
        ],
        AddF64 => [
            fop_eval(FOp::AddF64, a[0], b[0]),
            fop_eval(FOp::AddF64, a[1], b[1]),
        ],
        SubF64 => [
            fop_eval(FOp::SubF64, a[0], b[0]),
            fop_eval(FOp::SubF64, a[1], b[1]),
        ],
        MulF64 => [
            fop_eval(FOp::MulF64, a[0], b[0]),
            fop_eval(FOp::MulF64, a[1], b[1]),
        ],
        DivF64 => [
            fop_eval(FOp::DivF64, a[0], b[0]),
            fop_eval(FOp::DivF64, a[1], b[1]),
        ],
        AddF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::AddF32, x, y)),
        SubF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::SubF32, x, y)),
        MulF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::MulF32, x, y)),
        DivF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::DivF32, x, y)),
        UnpackLo8 | UnpackLo16 | UnpackLo32 | UnpackLo64 | UnpackHi8 | UnpackHi16 | UnpackHi32
        | UnpackHi64 => {
            let w = match op {
                UnpackLo8 | UnpackHi8 => 1,
                UnpackLo16 | UnpackHi16 => 2,
                UnpackLo32 | UnpackHi32 => 4,
                _ => 8,
            };
            let hi = matches!(op, UnpackHi8 | UnpackHi16 | UnpackHi32 | UnpackHi64);
            let (x, y) = (bytes_of(a), bytes_of(b));
            let mut r = [0u8; 16];
            let n = 16 / w / 2;
            let off = if hi { 8 } else { 0 };
            for k in 0..n {
                r[2 * k * w..2 * k * w + w].copy_from_slice(&x[off + k * w..off + k * w + w]);
                r[2 * k * w + w..2 * k * w + 2 * w]
                    .copy_from_slice(&y[off + k * w..off + k * w + w]);
            }
            of_bytes(r)
        }
        PackSs16To8 | PackUs16To8 => {
            let (x, y) = (lanes::<8>(a), lanes::<8>(b));
            let mut r = [0u64; 16];
            for k in 0..16 {
                let v = if k < 8 { x[k] } else { y[k - 8] } as u16 as i16 as i32;
                r[k] = if op == PackSs16To8 {
                    v.clamp(-128, 127) as i8 as u8 as u64
                } else {
                    v.clamp(0, 255) as u64
                };
            }
            from_lanes::<16>(r)
        }
        PackSs32To16 => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            let mut r = [0u64; 8];
            for k in 0..8 {
                let v = if k < 4 { x[k] } else { y[k - 4] } as u32 as i32;
                r[k] = v.clamp(-32768, 32767) as i16 as u16 as u64;
            }
            from_lanes::<8>(r)
        }
        MinF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::MinF32, x, y)),
        MaxF32 => map2::<4>(a, b, |x, y| fop_eval(FOp::MaxF32, x, y)),
        MinF64 => [
            fop_eval(FOp::MinF64, a[0], b[0]),
            fop_eval(FOp::MinF64, a[1], b[1]),
        ],
        MaxF64 => [
            fop_eval(FOp::MaxF64, a[0], b[0]),
            fop_eval(FOp::MaxF64, a[1], b[1]),
        ],
        SqrtF32 => map2::<4>(a, b, |_, y| fop_eval(FOp::SqrtF32, 0, y)),
        SqrtF64 => [
            fop_eval(FOp::SqrtF64, 0, b[0]),
            fop_eval(FOp::SqrtF64, 0, b[1]),
        ],
        RcpF32 => map2::<4>(a, b, |_, y| rcp32(y as u32) as u64),
        RsqrtF32 => map2::<4>(a, b, |_, y| rsqrt32(y as u32) as u64),
        CmpF32(p) => map2::<4>(a, b, |x, y| {
            let c = f64_cmp_code(
                f32::from_bits(x as u32) as f64,
                f32::from_bits(y as u32) as f64,
            );
            if cmp_pred(p, c) { 0xffff_ffff } else { 0 }
        }),
        CmpF64(p) => {
            let f = |x: u64, y: u64| {
                if cmp_pred(p, f64_cmp_code(f64::from_bits(x), f64::from_bits(y))) {
                    u64::MAX
                } else {
                    0
                }
            };
            [f(a[0], b[0]), f(a[1], b[1])]
        }
        AvgU8 => m8(|x, y| ((x as u16 + y as u16 + 1) >> 1) as u8),
        AvgU16 => m16(|x, y| ((x as u32 + y as u32 + 1) >> 1) as u16),
        AddSatS8 => m8(|x, y| (x as i8).saturating_add(y as i8) as u8),
        AddSatS16 => m16(|x, y| (x as i16).saturating_add(y as i16) as u16),
        SubSatS8 => m8(|x, y| (x as i8).saturating_sub(y as i8) as u8),
        SubSatS16 => m16(|x, y| (x as i16).saturating_sub(y as i16) as u16),
        MinS16 => m16(|x, y| (x as i16).min(y as i16) as u16),
        MaxS16 => m16(|x, y| (x as i16).max(y as i16) as u16),
        MulHiS16 => m16(|x, y| ((x as i16 as i32 * y as i16 as i32) >> 16) as u16),
        MulHiU16 => m16(|x, y| ((x as u32 * y as u32) >> 16) as u16),
        MAddWd => {
            let (x, y) = (lanes::<8>(a), lanes::<8>(b));
            let mut r = [0u64; 4];
            for k in 0..4 {
                let p0 =
                    (x[2 * k] as u16 as i16 as i32).wrapping_mul(y[2 * k] as u16 as i16 as i32);
                let p1 = (x[2 * k + 1] as u16 as i16 as i32)
                    .wrapping_mul(y[2 * k + 1] as u16 as i16 as i32);
                r[k] = p0.wrapping_add(p1) as u32 as u64;
            }
            from_lanes::<4>(r)
        }
        SadBw => {
            let (x, y) = (bytes_of(a), bytes_of(b));
            let mut r = [0u64; 2];
            for h in 0..2 {
                r[h] = (0..8)
                    .map(|k| (x[8 * h + k] as i32 - y[8 * h + k] as i32).unsigned_abs() as u64)
                    .sum();
            }
            r
        }
        AddSubF32 => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            from_lanes::<4>(std::array::from_fn(|k| {
                let f = if k % 2 == 0 { FOp::SubF32 } else { FOp::AddF32 };
                fop_eval(f, x[k], y[k])
            }))
        }
        AddSubF64 => [
            fop_eval(FOp::SubF64, a[0], b[0]),
            fop_eval(FOp::AddF64, a[1], b[1]),
        ],
        HAddF32 | HSubF32 => {
            let f = if op == HAddF32 {
                FOp::AddF32
            } else {
                FOp::SubF32
            };
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            from_lanes::<4>([
                fop_eval(f, x[0], x[1]),
                fop_eval(f, x[2], x[3]),
                fop_eval(f, y[0], y[1]),
                fop_eval(f, y[2], y[3]),
            ])
        }
        HAddF64 | HSubF64 => {
            let f = if op == HAddF64 {
                FOp::AddF64
            } else {
                FOp::SubF64
            };
            [fop_eval(f, a[0], a[1]), fop_eval(f, b[0], b[1])]
        }
        Shufb => {
            let (x, y) = (bytes_of(a), bytes_of(b));
            of_bytes(std::array::from_fn(|k| {
                if y[k] & 0x80 != 0 {
                    0
                } else {
                    x[(y[k] & 15) as usize]
                }
            }))
        }
        HAdd16 | HAddSat16 | HSub16 | HSubSat16 => {
            let (x, y) = (lanes::<8>(a), lanes::<8>(b));
            let f = |p: u64, q: u64| -> u64 {
                let (p, q) = (p as u16 as i16, q as u16 as i16);
                (match op {
                    HAdd16 => p.wrapping_add(q),
                    HAddSat16 => p.saturating_add(q),
                    HSub16 => p.wrapping_sub(q),
                    _ => p.saturating_sub(q),
                }) as u16 as u64
            };
            from_lanes::<8>(std::array::from_fn(|k| {
                let v = if k < 4 { &x } else { &y };
                f(v[2 * (k % 4)], v[2 * (k % 4) + 1])
            }))
        }
        HAdd32 | HSub32 => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            let f = |p: u64, q: u64| -> u64 {
                (if op == HAdd32 {
                    (p as u32).wrapping_add(q as u32)
                } else {
                    (p as u32).wrapping_sub(q as u32)
                }) as u64
            };
            from_lanes::<4>([f(x[0], x[1]), f(x[2], x[3]), f(y[0], y[1]), f(y[2], y[3])])
        }
        MAddUbSw => {
            let (x, y) = (bytes_of(a), bytes_of(b));
            from_lanes::<8>(std::array::from_fn(|k| {
                let p = x[2 * k] as i32 * y[2 * k] as i8 as i32;
                let q = x[2 * k + 1] as i32 * y[2 * k + 1] as i8 as i32;
                (p + q).clamp(-32768, 32767) as i16 as u16 as u64
            }))
        }
        MulHrsW => m16(|x, y| {
            let p = x as i16 as i32 * y as i16 as i32;
            (((p >> 14) + 1) >> 1) as u16
        }),
        Sign8 => m8(|x, y| match (y as i8).signum() {
            -1 => (x as i8).wrapping_neg() as u8,
            0 => 0,
            _ => x,
        }),
        Sign16 => m16(|x, y| match (y as i16).signum() {
            -1 => (x as i16).wrapping_neg() as u16,
            0 => 0,
            _ => x,
        }),
        Sign32 => m32(|x, y| match (y as i32).signum() {
            -1 => (x as i32).wrapping_neg() as u32,
            0 => 0,
            _ => x,
        }),
        Abs8 => m8(|_, y| (y as i8).unsigned_abs()),
        Abs16 => m16(|_, y| (y as i16).unsigned_abs()),
        Abs32 => m32(|_, y| (y as i32).unsigned_abs()),
        Align(n) => {
            // b is the low 16 of the 32 bytes, a the high
            let (x, y) = (bytes_of(a), bytes_of(b));
            of_bytes(std::array::from_fn(|k| {
                let at = k + n as usize;
                match at {
                    0..16 => y[at],
                    16..32 => x[at - 16],
                    _ => 0,
                }
            }))
        }
        MulS32x2 => [
            (a[0] as i32 as i64).wrapping_mul(b[0] as i32 as i64) as u64,
            (a[1] as i32 as i64).wrapping_mul(b[1] as i32 as i64) as u64,
        ],
        MinS8 => m8(|x, y| (x as i8).min(y as i8) as u8),
        MaxS8 => m8(|x, y| (x as i8).max(y as i8) as u8),
        MinU16 => m16(|x, y| x.min(y)),
        MaxU16 => m16(|x, y| x.max(y)),
        MinS32 => m32(|x, y| (x as i32).min(y as i32) as u32),
        MaxS32 => m32(|x, y| (x as i32).max(y as i32) as u32),
        MinU32 => m32(|x, y| x.min(y)),
        MaxU32 => m32(|x, y| x.max(y)),
        Eq64 => [
            if a[0] == b[0] { u64::MAX } else { 0 },
            if a[1] == b[1] { u64::MAX } else { 0 },
        ],
        Gt64S => [
            if (a[0] as i64) > (b[0] as i64) {
                u64::MAX
            } else {
                0
            },
            if (a[1] as i64) > (b[1] as i64) {
                u64::MAX
            } else {
                0
            },
        ],
        PackUs32To16 => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            from_lanes::<8>(std::array::from_fn(|k| {
                let v = if k < 4 { x[k] } else { y[k - 4] } as u32 as i32;
                v.clamp(0, 65535) as u64
            }))
        }
        Blend16(m) => {
            let (x, y) = (lanes::<8>(a), lanes::<8>(b));
            from_lanes::<8>(std::array::from_fn(|k| {
                if m >> k & 1 != 0 { y[k] } else { x[k] }
            }))
        }
        Blend32(m) => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            from_lanes::<4>(std::array::from_fn(|k| {
                if m >> k & 1 != 0 { y[k] } else { x[k] }
            }))
        }
        Blend64(m) => [
            if m & 1 != 0 { b[0] } else { a[0] },
            if m & 2 != 0 { b[1] } else { a[1] },
        ],
        Extend { from, to, signed } => {
            let y = bytes_of(b);
            let (from, to) = (from as usize, to as usize);
            let mut r = [0u8; 16];
            for k in 0..16 / to {
                let mut v = 0u64;
                for j in 0..from {
                    v |= (y[k * from + j] as u64) << (8 * j);
                }
                if signed {
                    v = sx(v, 8 * from as u32) as u64;
                }
                r[k * to..(k + 1) * to].copy_from_slice(&v.to_le_bytes()[..to]);
            }
            of_bytes(r)
        }
        RoundF32(m) => map2::<4>(a, b, |_, y| round_f32(y as u32, m) as u64),
        RoundF64(m) => [round_f64(b[0], m), round_f64(b[1], m)],
        DotF32(m) => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            let p: [u64; 4] = std::array::from_fn(|k| {
                if m >> (4 + k) & 1 != 0 {
                    fop_eval(FOp::MulF32, x[k], y[k])
                } else {
                    0
                }
            });
            let s = fop_eval(
                FOp::AddF32,
                fop_eval(FOp::AddF32, p[0], p[1]),
                fop_eval(FOp::AddF32, p[2], p[3]),
            );
            from_lanes::<4>(std::array::from_fn(|k| if m >> k & 1 != 0 { s } else { 0 }))
        }
        DotF64(m) => {
            let p: [u64; 2] = std::array::from_fn(|k| {
                if m >> (4 + k) & 1 != 0 {
                    fop_eval(FOp::MulF64, a[k], b[k])
                } else {
                    0
                }
            });
            let s = fop_eval(FOp::AddF64, p[0], p[1]);
            [
                if m & 1 != 0 { s } else { 0 },
                if m & 2 != 0 { s } else { 0 },
            ]
        }
        MpSadBw(m) => {
            let (x, y) = (bytes_of(a), bytes_of(b));
            let (ao, bo) = (((m >> 2) & 1) as usize * 4, (m & 3) as usize * 4);
            from_lanes::<8>(std::array::from_fn(|k| {
                (0..4)
                    .map(|j| (x[ao + k + j] as i32 - y[bo + j] as i32).unsigned_abs() as u64)
                    .sum()
            }))
        }
        MinPosU16 => {
            let y = lanes::<8>(b);
            let (mut at, mut min) = (0, y[0]);
            for (k, &v) in y.iter().enumerate().skip(1) {
                if v < min {
                    (at, min) = (k as u64, v);
                }
            }
            [min | at << 16, 0]
        }
        InsertPs(m) => {
            let (x, y) = (lanes::<4>(a), lanes::<4>(b));
            let mut r = x;
            r[(m >> 4 & 3) as usize] = y[(m >> 6) as usize];
            for (k, l) in r.iter_mut().enumerate() {
                if m >> k & 1 != 0 {
                    *l = 0;
                }
            }
            from_lanes::<4>(r)
        }
        PcmpIStrI(m) | PcmpIStrM(m) => {
            let (la, lb) = (pcmpstr_len(a, m), pcmpstr_len(b, m));
            let (res, flags) = pcmpstr(a, b, la, lb, m);
            if matches!(op, PcmpIStrI(_)) {
                [pcmpstr_index(res, m), flags]
            } else {
                pcmpstr_mask(res, m)
            }
        }
    }
}

/// roundps / roundss of one lane (`imm`: the instruction's immediate; bit 2, MXCSR's mode, is round to nearest even
/// here as everywhere in the model). A NaN comes back quiet.
fn round_f32(x: u32, imm: u8) -> u32 {
    let f = f32::from_bits(x);
    if f.is_nan() {
        return x | 0x0040_0000;
    }
    (match if imm & 4 != 0 { 0 } else { imm & 3 } {
        0 => f.round_ties_even(),
        1 => f.floor(),
        2 => f.ceil(),
        _ => f.trunc(),
    })
    .to_bits()
}

fn round_f64(x: u64, imm: u8) -> u64 {
    let f = f64::from_bits(x);
    if f.is_nan() {
        return x | 0x0008_0000_0000_0000;
    }
    (match if imm & 4 != 0 { 0 } else { imm & 3 } {
        0 => f.round_ties_even(),
        1 => f.floor(),
        2 => f.ceil(),
        _ => f.trunc(),
    })
    .to_bits()
}

/// The length of a string of SSE4.2's string instructions with implicit lengths: its elements before the first
/// zero one (bytes or words, as `imm` says), at most all of them.
fn pcmpstr_len(x: [u64; 2], imm: u8) -> usize {
    let b = bytes_of(x);
    if imm & 1 != 0 {
        (0..8)
            .find(|&k| b[2 * k] == 0 && b[2 * k + 1] == 0)
            .unwrap_or(8)
    } else {
        (0..16).find(|&k| b[k] == 0).unwrap_or(16)
    }
}

/// The length of a string of the explicit-length forms (pcmpestri, pcmpestrm): the register's absolute value (as a
/// `size`-byte signed number), at most the elements of a vector.
pub fn pcmpstr_explicit_len(r: u64, size: u32, imm: u8) -> usize {
    let n = if size == 8 {
        (r as i64).unsigned_abs()
    } else {
        (r as i32).unsigned_abs() as u64
    };
    n.min(if imm & 1 != 0 { 8 } else { 16 }) as usize
}

/// The comparison of SSE4.2's string instructions (Intel SDM 4.1): the strings a (its first `la` elements) and b
/// (`lb`), the immediate's format, aggregation and polarity. Returns IntRes2 and the arithmetic flags (CF: IntRes2
/// is not zero, ZF: b is shorter than a vector, SF: a is, OF: IntRes2's bit 0).
pub fn pcmpstr(a: [u64; 2], b: [u64; 2], la: usize, lb: usize, imm: u8) -> (u32, u64) {
    let words = imm & 1 != 0;
    let signed = imm & 2 != 0;
    let upper = if words { 8 } else { 16 };
    let (xa, xb) = (bytes_of(a), bytes_of(b));
    let el = |x: &[u8; 16], k: usize| -> i32 {
        if words {
            let v = u16::from_le_bytes([x[2 * k], x[2 * k + 1]]);
            if signed { v as i16 as i32 } else { v as i32 }
        } else if signed {
            x[k] as i8 as i32
        } else {
            x[k] as i32
        }
    };
    let (va, vb) = (|i: usize| i < la, |j: usize| j < lb);
    let mut r1 = 0u32;
    for j in 0..upper {
        let bit = match (imm >> 2) & 3 {
            // equal any: b's element j is one of a's
            0 => vb(j) && (0..upper).any(|i| va(i) && el(&xa, i) == el(&xb, j)),
            // ranges: b's element j is in one of the ranges a's pairs of elements give
            1 => {
                vb(j)
                    && (0..upper / 2).any(|k| {
                        va(2 * k)
                            && va(2 * k + 1)
                            && el(&xb, j) >= el(&xa, 2 * k)
                            && el(&xb, j) <= el(&xa, 2 * k + 1)
                    })
            }
            // equal each: the elements j are equal (both invalid: true)
            2 => match (va(j), vb(j)) {
                (false, false) => true,
                (true, true) => el(&xa, j) == el(&xb, j),
                _ => false,
            },
            // equal ordered: a is found in b at element j (a's invalid elements match anything; b's do not)
            _ => (0..upper - j).all(|k| !va(k) || (vb(j + k) && el(&xa, k) == el(&xb, j + k))),
        };
        r1 |= (bit as u32) << j;
    }
    let full = (1u32 << upper) - 1;
    let r2 = match (imm >> 4) & 3 {
        0 | 2 => r1,
        1 => !r1 & full,
        // negated in b's valid elements only
        _ => r1 ^ ((1u32 << lb) - 1),
    };
    let flags = (r2 != 0) as u64
        | ((lb < upper) as u64) << 6
        | ((la < upper) as u64) << 7
        | ((r2 & 1) as u64) << 11;
    (r2, flags)
}

/// pcmpistri, pcmpestri: the index of IntRes2's lowest (or, imm's bit 6, highest) set bit, or the elements of a
/// vector if there is none.
pub fn pcmpstr_index(res: u32, imm: u8) -> u64 {
    if res == 0 {
        if imm & 1 != 0 { 8 } else { 16 }
    } else if imm & 0x40 == 0 {
        res.trailing_zeros() as u64
    } else {
        31 - res.leading_zeros() as u64
    }
}

/// pcmpistrm, pcmpestrm: IntRes2 as bits, or (imm's bit 6) each bit widened to its element.
pub fn pcmpstr_mask(res: u32, imm: u8) -> [u64; 2] {
    if imm & 0x40 == 0 {
        return [res as u64, 0];
    }
    let w = if imm & 1 != 0 { 2 } else { 1 };
    of_bytes(std::array::from_fn(|k| {
        if res >> (k / w) & 1 != 0 { 0xff } else { 0 }
    }))
}

pub fn vimm_eval(op: VImm, a: [u64; 2], imm: u8) -> [u64; 2] {
    let c = imm as u32;
    match op {
        VImm::Shl16 => map2::<8>(a, a, |x, _| if c > 15 { 0 } else { (x << c) & 0xffff }),
        VImm::Shl32 => map2::<4>(a, a, |x, _| if c > 31 { 0 } else { (x << c) & 0xffff_ffff }),
        VImm::Shl64 => [
            if c > 63 { 0 } else { a[0] << c },
            if c > 63 { 0 } else { a[1] << c },
        ],
        VImm::Shr16 => map2::<8>(a, a, |x, _| if c > 15 { 0 } else { x >> c }),
        VImm::Shr32 => map2::<4>(a, a, |x, _| if c > 31 { 0 } else { x >> c }),
        VImm::Shr64 => [
            if c > 63 { 0 } else { a[0] >> c },
            if c > 63 { 0 } else { a[1] >> c },
        ],
        VImm::Sar16 => map2::<8>(a, a, |x, _| (sx(x, 16) >> c.min(15)) as u64 & 0xffff),
        VImm::Sar32 => map2::<4>(a, a, |x, _| (sx(x, 32) >> c.min(31)) as u64 & 0xffff_ffff),
        VImm::ShlBytes | VImm::ShrBytes => {
            let b = bytes_of(a);
            let n = c.min(16) as usize;
            let mut r = [0u8; 16];
            for k in 0..16 {
                r[k] = if op == VImm::ShlBytes {
                    if k >= n { b[k - n] } else { 0 }
                } else if k + n < 16 {
                    b[k + n]
                } else {
                    0
                };
            }
            of_bytes(r)
        }
        VImm::Shuf32 => {
            let l = lanes::<4>(a);
            from_lanes::<4>([
                l[(c & 3) as usize],
                l[((c >> 2) & 3) as usize],
                l[((c >> 4) & 3) as usize],
                l[((c >> 6) & 3) as usize],
            ])
        }
        VImm::ShufLo16 => {
            let l = lanes::<8>(a);
            from_lanes::<8>([
                l[(c & 3) as usize],
                l[((c >> 2) & 3) as usize],
                l[((c >> 4) & 3) as usize],
                l[((c >> 6) & 3) as usize],
                l[4],
                l[5],
                l[6],
                l[7],
            ])
        }
        VImm::ShufHi16 => {
            let l = lanes::<8>(a);
            from_lanes::<8>([
                l[0],
                l[1],
                l[2],
                l[3],
                l[4 + (c & 3) as usize],
                l[4 + ((c >> 2) & 3) as usize],
                l[4 + ((c >> 4) & 3) as usize],
                l[4 + ((c >> 6) & 3) as usize],
            ])
        }
    }
}

pub fn vshuf_eval(a: [u64; 2], b: [u64; 2], imm: u8, esize: u32) -> [u64; 2] {
    if esize == 8 {
        [a[(imm & 1) as usize], b[((imm >> 1) & 1) as usize]]
    } else {
        let (x, y) = (lanes::<4>(a), lanes::<4>(b));
        from_lanes::<4>([
            x[(imm & 3) as usize],
            x[((imm >> 2) & 3) as usize],
            y[((imm >> 4) & 3) as usize],
            y[((imm >> 6) & 3) as usize],
        ])
    }
}

/// Integer operations, shared by the interpreter and constant folding in the translator.
#[inline]
pub fn bin_eval(op: Bin, a: u64, b: u64) -> u64 {
    match op {
        Bin::Add => a.wrapping_add(b),
        Bin::Sub => a.wrapping_sub(b),
        Bin::And => a & b,
        Bin::Or => a | b,
        Bin::Xor => a ^ b,
        // shift counts are taken modulo 64 (as in wasm); the semantics mask or guard larger counts
        Bin::Shl => a << (b & 63),
        Bin::Shr => a >> (b & 63),
        Bin::Sar => ((a as i64) >> (b & 63)) as u64,
        Bin::Mul => a.wrapping_mul(b),
        Bin::MulHiU => ((a as u128 * b as u128) >> 64) as u64,
        Bin::MulHiS => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
        Bin::Rotl => a.rotate_left(b as u32),
        Bin::Rotr => a.rotate_right(b as u32),
    }
}
#[inline]
pub fn un_eval(op: Un, a: u64) -> u64 {
    match op {
        Un::Not => !a,
        Un::Neg => a.wrapping_neg(),
        Un::Bswap64 => a.swap_bytes(),
        Un::Bswap32 => (a as u32).swap_bytes() as u64,
        Un::Popcnt64 => a.count_ones() as u64,
        Un::Ctz64 => a.trailing_zeros() as u64,
        Un::Clz64 => a.leading_zeros() as u64,
    }
}
#[inline]
pub fn cmp_eval(op: Cmp, a: u64, b: u64) -> bool {
    match op {
        Cmp::Eq => a == b,
        Cmp::Ne => a != b,
        Cmp::Ult => a < b,
        Cmp::Ule => a <= b,
        Cmp::Slt => (a as i64) < (b as i64),
        Cmp::Sle => (a as i64) <= (b as i64),
    }
}

pub fn cond_eval(f: u64, cc: Cond) -> bool {
    let (cf, zf, sf, of, pf) = (
        f & CF != 0,
        f & ZF != 0,
        f & SF != 0,
        f & OF != 0,
        f & PF != 0,
    );
    match cc {
        Cond::O => of,
        Cond::NO => !of,
        Cond::B => cf,
        Cond::AE => !cf,
        Cond::E => zf,
        Cond::NE => !zf,
        Cond::BE => cf || zf,
        Cond::A => !cf && !zf,
        Cond::S => sf,
        Cond::NS => !sf,
        Cond::P => pf,
        Cond::NP => !pf,
        Cond::L => sf != of,
        Cond::GE => sf == of,
        Cond::LE => zf || sf != of,
        Cond::G => !zf && sf == of,
    }
}

/// Division helpers shared by both backends. Returns None for #DE.
pub fn divide(h: Helper, hi: u64, lo: u64, d: u64, size: u32) -> Option<u64> {
    let bits = size * 8;
    let m = mask(size);
    match h {
        Helper::DivU | Helper::DivRemU => {
            let d = d & m;
            if d == 0 {
                return None;
            }
            let n = ((hi as u128 & m as u128) << bits) | (lo & m) as u128;
            let q = n / d as u128;
            if q > m as u128 {
                return None;
            }
            Some(if h == Helper::DivU {
                q as u64
            } else {
                (n % d as u128) as u64
            })
        }
        _ => {
            let d = sx(d & m, bits) as i128;
            if d == 0 {
                return None;
            }
            let n = ((((hi & m) as u128) << bits) | (lo & m) as u128) as i128;
            let n = (n << (128 - 2 * bits)) >> (128 - 2 * bits);
            if n == i128::MIN && d == -1 {
                return None;
            }
            let q = n / d;
            let lim = 1i128 << (bits - 1);
            if q >= lim || q < -lim {
                return None;
            }
            Some(if h == Helper::DivS {
                q as u64 & m
            } else {
                (n % d) as u64 & m
            })
        }
    }
}

impl<'a, M: LinearMem> Ops for Exec<'a, M> {
    type V = u64;
    type B = bool;
    type X = [u64; 2];

    #[inline]
    fn c(&mut self, v: u64) -> u64 {
        v
    }
    #[inline]
    fn gpr(&mut self, r: usize) -> u64 {
        self.st.gpr[r]
    }
    #[inline]
    fn set_gpr(&mut self, r: usize, v: u64) {
        if self.fault.is_none() {
            self.st.gpr[r] = v
        }
    }
    #[inline]
    fn bin(&mut self, op: Bin, a: u64, b: u64) -> u64 {
        bin_eval(op, a, b)
    }
    #[inline]
    fn un(&mut self, op: Un, a: u64) -> u64 {
        un_eval(op, a)
    }
    #[inline]
    fn sext(&mut self, a: u64, bits: u32) -> u64 {
        if bits >= 64 { a } else { sx(a, bits) as u64 }
    }
    #[inline]
    fn cmp(&mut self, op: Cmp, a: u64, b: u64) -> bool {
        cmp_eval(op, a, b)
    }
    #[inline]
    fn not_b(&mut self, c: bool) -> bool {
        !c
    }
    #[inline]
    fn select(&mut self, c: bool, a: u64, b: u64) -> u64 {
        if c { a } else { b }
    }
    #[inline]
    fn b2v(&mut self, c: bool) -> u64 {
        c as u64
    }
    #[inline]
    fn load(&mut self, addr: u64, size: u32) -> u64 {
        if self.fault.is_some() {
            return 0;
        }
        let mut b = [0u8; 8];
        if let Err(f) = self.mem.read(self.st, addr, &mut b[..size as usize], false) {
            self.fault = Some(f);
            return 0;
        }
        u64::from_le_bytes(b)
    }
    fn load_w(&mut self, addr: u64, size: u32) -> u64 {
        if self.fault.is_some() {
            return 0;
        }
        let mut b = [0u8; 8];
        if let Err(f) = self
            .mem
            .read_for_write(self.st, addr, &mut b[..size as usize])
        {
            self.fault = Some(f);
            return 0;
        }
        if let Some(l) = &mut self.locked {
            l.read.get_or_insert((addr, size, u64::from_le_bytes(b)));
        }
        u64::from_le_bytes(b)
    }
    #[inline]
    fn store(&mut self, addr: u64, size: u32, v: u64) {
        if self.fault.is_some() {
            return;
        }
        if let Some(Locked {
            read: Some((a, s, old)),
            ..
        }) = self.locked
        {
            if a == addr && s == size {
                match self.mem.compare_exchange(self.st, addr, size, old, v) {
                    Ok(true) => {}
                    Ok(false) => self.locked.as_mut().unwrap().interfered = true,
                    Err(f) => self.fault = Some(f),
                }
                return;
            }
        }
        if let Err(f) = self
            .mem
            .write(self.st, addr, &v.to_le_bytes()[..size as usize], false)
        {
            self.fault = Some(f);
        }
    }
    fn load128(&mut self, addr: u64) -> [u64; 2] {
        if self.fault.is_some() {
            return [0, 0];
        }
        let mut b = [0u8; 16];
        if let Err(f) = self.mem.read(self.st, addr, &mut b, false) {
            self.fault = Some(f);
            return [0, 0];
        }
        of_bytes(b)
    }
    fn store128(&mut self, addr: u64, v: [u64; 2]) {
        if self.fault.is_some() {
            return;
        }
        if let Err(f) = self.mem.write(self.st, addr, &bytes_of(v), false) {
            self.fault = Some(f);
        }
    }
    #[inline]
    fn legacy_ea(&mut self) -> Option<u64> {
        self.legacy_ea
    }
    fn fs_base(&mut self) -> u64 {
        self.st.seg[seg::FS].base
    }
    #[inline]
    fn gs_base(&mut self) -> u64 {
        self.st.seg[seg::GS].base
    }

    #[inline]
    fn set_flags(&mut self, k: FlagKind, size: u32, a: u64, b: u64, r: u64, extra: u64) {
        if self.fault.is_some() {
            return;
        }
        let f = materialize(k as u32, size, a, b, r, extra);
        self.st.rflags = (self.st.rflags & !crate::arch::rflags::ARITH) | f;
    }
    #[inline]
    fn cond(&mut self, cc: Cond) -> bool {
        cond_eval(self.st.arith_flags(), cc)
    }
    #[inline]
    fn carry(&mut self) -> u64 {
        self.st.rflags & CF
    }
    #[inline]
    fn flags(&mut self) -> u64 {
        self.st.arith_flags()
    }
    #[inline]
    fn df(&mut self) -> u64 {
        (self.st.rflags & DF != 0) as u64
    }
    fn set_df(&mut self, v: bool) {
        if self.fault.is_some() {
            return;
        }
        if v {
            self.st.rflags |= DF
        } else {
            self.st.rflags &= !DF
        }
    }
    fn rflags(&mut self) -> u64 {
        self.st.rflags
    }
    fn set_rflags(&mut self, v: u64) {
        if self.fault.is_none() {
            self.st.set_rflags(v)
        }
    }

    #[inline]
    fn xmm(&mut self, r: usize) -> [u64; 2] {
        self.st.fpu.xmm[r]
    }
    #[inline]
    fn set_xmm(&mut self, r: usize, v: [u64; 2]) {
        if self.fault.is_none() {
            self.st.fpu.xmm[r] = v
        }
    }
    #[inline]
    fn mm(&mut self, r: usize) -> u64 {
        self.st.fpu.st[r][0]
    }
    #[inline]
    fn set_mm(&mut self, r: usize, v: u64) {
        if self.fault.is_none() {
            self.st.fpu.st[r] = [v, 0xffff]
        }
    }
    #[inline]
    fn mmx_state(&mut self, emms: bool) {
        if self.fault.is_none() {
            self.st.fpu.x87_top = 0;
            self.st.fpu.x87_tag = if emms { 0xffff } else { 0 };
        }
    }
    #[inline]
    fn x_from(&mut self, lo: u64, hi: u64) -> [u64; 2] {
        [lo, hi]
    }
    #[inline]
    fn x_lo(&mut self, x: [u64; 2]) -> u64 {
        x[0]
    }
    #[inline]
    fn x_hi(&mut self, x: [u64; 2]) -> u64 {
        x[1]
    }
    fn vop(&mut self, op: VOp, a: [u64; 2], b: [u64; 2]) -> [u64; 2] {
        vop_eval(op, a, b)
    }
    fn vimm(&mut self, op: VImm, a: [u64; 2], imm: u8) -> [u64; 2] {
        vimm_eval(op, a, imm)
    }
    fn vmask8(&mut self, a: [u64; 2]) -> u64 {
        let b = bytes_of(a);
        let mut m = 0u64;
        for (k, x) in b.iter().enumerate() {
            m |= ((x >> 7) as u64) << k;
        }
        m
    }
    fn vshuf(&mut self, a: [u64; 2], b: [u64; 2], imm: u8, esize: u32) -> [u64; 2] {
        vshuf_eval(a, b, imm, esize)
    }
    fn fop(&mut self, op: FOp, a: u64, b: u64) -> u64 {
        fop_eval(op, a, b)
    }

    fn helper(&mut self, h: Helper, args: &[u64]) -> u64 {
        match h {
            Helper::Cpuid => {
                let r = self.mem.platform().cpuid(args[0] as u32, args[1] as u32);
                for k in 0..4 {
                    self.out[k] = r[k] as u64;
                }
                0
            }
            Helper::Rdtsc => self
                .mem
                .platform()
                .tsc()
                .wrapping_add(self.st.sys.tsc_offset),
            Helper::Cmpxchg16 => {
                let addr = args[0];
                if addr & 15 != 0 {
                    if self.fault.is_none() {
                        self.fault = Some(Exception::new(Exception::GP, Some(0)));
                    }
                    return 0;
                }
                let expected = args[1] as u128 | (args[2] as u128) << 64;
                let new = args[3] as u128 | (args[4] as u128) << 64;
                // (unequal, the bytes are written back as they were: the compare-and-swap of them with themselves
                // says they were that at one moment)
                loop {
                    let mut b = [0u8; 16];
                    if let Err(e) = self.mem.read_for_write(self.st, addr, &mut b) {
                        self.fault.get_or_insert(e);
                        return 0;
                    }
                    let now = u128::from_le_bytes(b);
                    let eq = now == expected;
                    match self.mem.compare_exchange_16(
                        self.st,
                        addr,
                        now,
                        if eq { new } else { now },
                    ) {
                        Ok(true) => {
                            self.out[0] = now as u64;
                            self.out[1] = (now >> 64) as u64;
                            return eq as u64;
                        }
                        Ok(false) => continue,
                        Err(e) => {
                            self.fault.get_or_insert(e);
                            return 0;
                        }
                    }
                }
            }
            Helper::PcmpEStr => {
                let (a, b, imm, size) = (
                    [args[0], args[1]],
                    [args[2], args[3]],
                    args[6] as u8,
                    args[7] as u32,
                );
                let la = pcmpstr_explicit_len(args[4], size, imm);
                let lb = pcmpstr_explicit_len(args[5], size, imm);
                let (res, flags) = pcmpstr(a, b, la, lb, imm);
                let mask = pcmpstr_mask(res, imm);
                self.out[0] = mask[0];
                self.out[1] = mask[1];
                self.out[2] = flags;
                pcmpstr_index(res, imm)
            }
            _ => match divide(h, args[0], args[1], args[2], args[3] as u32) {
                Some(v) => v,
                None => {
                    if self.fault.is_none() {
                        self.fault = Some(Exception {
                            vector: Exception::DE,
                            error_code: None,
                            cr2: None,
                        });
                    }
                    0
                }
            },
        }
    }
    fn helper_out(&mut self, i: usize) -> u64 {
        self.out[i]
    }
    fn x87(&mut self, i: &iced_x86::Instruction, addr: Option<u64>) -> u64 {
        if self.fault.is_some() {
            return 0;
        }
        // the routine works on a copy of the FPU state and reads the rest of the state for its memory accesses
        let mut fpu = self.st.fpu.clone();
        let mut w = X87Wrap {
            m: &mut *self.mem,
            st: &*self.st,
            fault: None,
        };
        let r = crate::x87::run(&mut fpu, &mut w, i, addr);
        let wf = w.fault;
        if r.is_ok() {
            self.st.fpu = fpu;
        }
        match r {
            Ok(v) => v,
            Err(()) => {
                self.fault = Some(wf.unwrap_or(Exception::gp(0)));
                0
            }
        }
    }
    #[inline]
    fn if_then(&mut self, c: bool, then: &mut dyn FnMut(&mut Self)) {
        if c {
            then(self)
        }
    }
    fn rep_loop(&mut self, cond: RepCond, body: &mut dyn FnMut(&mut Self)) {
        let mut done = 0;
        while self.st.gpr[1] != 0 {
            if done == REP_SLICE {
                self.again = true;
                return;
            }
            done += 1;
            body(self);
            if self.fault.is_some() {
                return;
            }
            self.st.gpr[1] -= 1;
            match cond {
                RepCond::Count => {}
                RepCond::WhileEqual => {
                    if !self.cond(Cond::E) {
                        break;
                    }
                }
                RepCond::WhileNotEqual => {
                    if self.cond(Cond::E) {
                        break;
                    }
                }
            }
        }
    }
}
