//! Floating-point arithmetic as RISC-V defines it (F, D, Zfh, Zfa), on half, single and double precision values
//! held as bits.
//!
//! The arithmetic itself is `rustc_apfloat`'s (IEEE 754, every rounding mode, the exception flags); RISC-V's rules
//! are added around it: every NaN a computation makes is the canonical NaN (no payload is propagated), tininess is
//! detected after rounding, the fused multiply-adds raise the invalid flag for infinity times zero even with a quiet
//! NaN addend, conversions to integers saturate (a NaN to the largest number), the flags accrue in `fflags`.

use rustc_apfloat::ieee::{Double, Half, Single};
use rustc_apfloat::{Float, FloatConvert, Round, Status, StatusAnd};

/// A floating-point format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prec {
    H,
    S,
    D,
}

impl Prec {
    pub fn bits(self) -> u32 {
        match self {
            Prec::H => 16,
            Prec::S => 32,
            Prec::D => 64,
        }
    }
    fn frac_bits(self) -> u32 {
        match self {
            Prec::H => 10,
            Prec::S => 23,
            Prec::D => 52,
        }
    }
    fn exp_mask(self) -> u64 {
        match self {
            Prec::H => 0x1f,
            Prec::S => 0xff,
            Prec::D => 0x7ff,
        }
    }
    pub fn sign(self) -> u64 {
        1 << (self.bits() - 1)
    }
    pub fn mask(self) -> u64 {
        if self == Prec::D {
            u64::MAX
        } else {
            (1 << self.bits()) - 1
        }
    }
    fn exp(self, v: u64) -> u64 {
        (v >> self.frac_bits()) & self.exp_mask()
    }
    fn frac(self, v: u64) -> u64 {
        v & ((1 << self.frac_bits()) - 1)
    }
    pub fn is_nan(self, v: u64) -> bool {
        self.exp(v) == self.exp_mask() && self.frac(v) != 0
    }
    pub fn is_snan(self, v: u64) -> bool {
        self.is_nan(v) && v >> (self.frac_bits() - 1) & 1 == 0
    }
    pub fn is_inf(self, v: u64) -> bool {
        self.exp(v) == self.exp_mask() && self.frac(v) == 0
    }
    pub fn is_zero(self, v: u64) -> bool {
        v & !self.sign() & self.mask() == 0
    }
    pub fn is_denormal(self, v: u64) -> bool {
        self.exp(v) == 0 && self.frac(v) != 0
    }
    pub fn is_neg(self, v: u64) -> bool {
        v & self.sign() != 0
    }
    /// The canonical NaN.
    pub fn nan(self) -> u64 {
        match self {
            Prec::H => 0x7e00,
            Prec::S => 0x7fc0_0000,
            Prec::D => 0x7ff8_0000_0000_0000,
        }
    }
    pub fn inf(self, neg: bool) -> u64 {
        (self.exp_mask() << self.frac_bits()) | if neg { self.sign() } else { 0 }
    }
    pub fn zero(self, neg: bool) -> u64 {
        if neg { self.sign() } else { 0 }
    }
    /// the largest finite number
    pub fn max_normal(self, neg: bool) -> u64 {
        self.inf(neg) - 1
    }
    fn min_normal(self) -> u64 {
        1 << self.frac_bits()
    }

    /// The value of the format held in a floating-point register: a narrower one must be NaN-boxed (the bits above
    /// it all ones), otherwise it reads as the canonical NaN.
    pub fn unbox(self, reg: u64) -> u64 {
        if self == Prec::D || reg | self.mask() == u64::MAX {
            reg & self.mask()
        } else {
            self.nan()
        }
    }
    /// A value of the format as a register holds it (NaN-boxed).
    pub fn boxed(self, v: u64) -> u64 {
        v | !self.mask()
    }
}

/// `fflags`.
pub mod flag {
    pub const NX: u32 = 1 << 0;
    pub const UF: u32 = 1 << 1;
    pub const OF: u32 = 1 << 2;
    pub const DZ: u32 = 1 << 3;
    pub const NV: u32 = 1 << 4;
}

/// A rounding mode field (an instruction's rm, `fcsr.frm`): RNE, RTZ, RDN, RUP, RMM; 5 and 6 are reserved, 7 is
/// dynamic.
pub fn round_of(rm: u32) -> Option<Round> {
    Some(match rm {
        0 => Round::NearestTiesToEven,
        1 => Round::TowardZero,
        2 => Round::TowardNegative,
        3 => Round::TowardPositive,
        4 => Round::NearestTiesToAway,
        _ => return None,
    })
}

macro_rules! with {
    ($p:expr, $t:ident => $body:expr) => {
        match $p {
            Prec::H => {
                type $t = Half;
                $body
            }
            Prec::S => {
                type $t = Single;
                $body
            }
            Prec::D => {
                type $t = Double;
                $body
            }
        }
    };
}

/// The binary operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

/// The comparisons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Lt,
    Le,
}

/// The rounding mode of an operation and the flags it raises.
pub struct Fpu {
    pub rm: Round,
    pub flags: u32,
}

fn scaled<F: Float>(v: F, s: i32) -> F {
    v.scalbn(s)
}

impl Fpu {
    pub fn new(rm: Round) -> Fpu {
        Fpu { rm, flags: 0 }
    }
    pub fn raise(&mut self, f: u32) {
        self.flags |= f;
    }

    /// The flags and result of an operation done by apfloat, with RISC-V's rules: a NaN result is the canonical NaN;
    /// tininess is detected after rounding (`tiny`, asked for a result of the smallest normal magnitude that is
    /// inexact: the result rounded with an unbounded exponent is below the smallest normal); the overflow of a
    /// largest finite result (`overflowed`: the exact result is at least 2^(emax + 1)), which apfloat does not
    /// report when the rounding mode keeps the result finite.
    fn finish(
        &mut self,
        p: Prec,
        r: StatusAnd<u64>,
        tiny: impl FnOnce() -> bool,
        overflowed: impl FnOnce() -> bool,
    ) -> u64 {
        let mut v = r.value;
        let mut s = r.status;
        if p.is_nan(v) {
            v = p.nan();
        }
        let inexact = s.contains(Status::INEXACT);
        if v & !p.sign() == p.max_normal(false)
            && inexact
            && !s.contains(Status::OVERFLOW)
            && overflowed()
        {
            s |= Status::OVERFLOW;
        }
        if !p.is_nan(v) {
            let t = if p.is_denormal(v) || p.is_zero(v) {
                inexact
            } else if v & !p.sign() == p.min_normal() && inexact {
                tiny()
            } else {
                false
            };
            if t {
                s |= Status::UNDERFLOW;
            } else {
                s &= !Status::UNDERFLOW;
            }
        }
        let mut f = 0;
        if s.contains(Status::INVALID_OP) {
            f |= flag::NV;
        }
        if s.contains(Status::DIV_BY_ZERO) {
            f |= flag::DZ;
        }
        if s.contains(Status::OVERFLOW) {
            f |= flag::OF;
        }
        if s.contains(Status::UNDERFLOW) {
            f |= flag::UF;
        }
        if inexact {
            f |= flag::NX;
        }
        self.raise(f);
        v
    }

    /// A NaN operand: the invalid flag if any is signaling; the canonical NaN.
    fn nans(&mut self, p: Prec, ops: &[u64]) -> Option<u64> {
        if ops.iter().any(|v| p.is_snan(*v)) {
            self.raise(flag::NV);
        }
        ops.iter().any(|v| p.is_nan(*v)).then(|| p.nan())
    }

    /// FADD, FSUB, FMUL, FDIV.
    pub fn op(&mut self, op: Op, p: Prec, a: u64, b: u64) -> u64 {
        // (an invalid operation of two numbers, such as inf - inf, apfloat reports; a NaN operand gives the canonical
        // NaN without it)
        if let Some(n) = self.nans(p, &[a, b]) {
            return n;
        }
        let calc = |s: i32, rm: Round| -> StatusAnd<u64> {
            with!(p, F => {
                let x = F::from_bits(a as u128);
                let y = F::from_bits(b as u128);
                let r = match op {
                    Op::Add => scaled(x, s).add_r(scaled(y, s), rm),
                    Op::Sub => scaled(x, s).sub_r(scaled(y, s), rm),
                    Op::Mul => scaled(x, s).mul_r(y, rm),
                    Op::Div => scaled(x, s).div_r(y, rm),
                };
                r.map(|v| v.to_bits() as u64)
            })
        };
        let rm = self.rm;
        let r = calc(0, rm);
        let up = p.frac_bits() as i32 + 2;
        self.finish(
            p,
            r,
            // (scaled up, the exact result is rounded to the format's bits without reaching the subnormal range: below
            // the smallest normal scaled the same, it is tiny)
            || p.exp(calc(up, rm).value) < up as u64 + 1,
            // (halved and rounded toward zero, at least 2^emax)
            || {
                let t = calc(-1, Round::TowardZero).value;
                !p.is_nan(t) && p.exp(t) >= p.exp_mask() - 1
            },
        )
    }

    /// The fused multiply-adds: `±(a * b) ± c`, rounded once.
    pub fn mul_add(
        &mut self,
        p: Prec,
        a: u64,
        b: u64,
        c: u64,
        neg_product: bool,
        neg_addend: bool,
    ) -> u64 {
        let inf_zero = (p.is_inf(a) && p.is_zero(b)) || (p.is_zero(a) && p.is_inf(b));
        if inf_zero {
            if p.is_snan(c) {
                self.raise(flag::NV);
            }
            self.raise(flag::NV);
            return p.nan();
        }
        if let Some(n) = self.nans(p, &[a, b, c]) {
            return n;
        }
        let a = if neg_product { a ^ p.sign() } else { a };
        let c = if neg_addend { c ^ p.sign() } else { c };
        let calc = |s: i32, rm: Round| -> StatusAnd<u64> {
            with!(p, F => {
                let x = F::from_bits(a as u128);
                let y = F::from_bits(b as u128);
                let z = F::from_bits(c as u128);
                scaled(x, s).mul_add_r(y, scaled(z, s), rm).map(|v| v.to_bits() as u64)
            })
        };
        let rm = self.rm;
        let r = calc(0, rm);
        let up = p.frac_bits() as i32 + 2;
        self.finish(
            p,
            r,
            || p.exp(calc(up, rm).value) < up as u64 + 1,
            || {
                let t = calc(-1, Round::TowardZero).value;
                !p.is_nan(t) && p.exp(t) >= p.exp_mask() - 1
            },
        )
    }

    /// FSQRT.
    pub fn sqrt(&mut self, p: Prec, a: u64) -> u64 {
        if let Some(n) = self.nans(p, &[a]) {
            return n;
        }
        if p.is_zero(a) {
            return a;
        }
        if p.is_neg(a) {
            self.raise(flag::NV);
            return p.nan();
        }
        if p.is_inf(a) {
            return a;
        }
        // the exact value as a double (exact for every format), its square root rounded to nearest, then to the
        // format in the rounding mode; for doubles the residual decides the directed roundings
        let x = to_f64(p, a);
        if p == Prec::D {
            // (scaled by an even power of two, so that the residual cannot underflow; the root scales by half that)
            let k = if x < 2f64.powi(-900) {
                600
            } else if x > 2f64.powi(900) {
                -600
            } else {
                0
            };
            let xs = x * 2f64.powi(k);
            let ss = xs.sqrt();
            let e = (-ss).mul_add(ss, xs);
            let mut r = ss;
            match self.rm {
                Round::TowardPositive if e > 0.0 => r = next_up(r),
                Round::TowardNegative | Round::TowardZero if e < 0.0 => r = next_down(r),
                _ => {}
            }
            if e != 0.0 {
                self.raise(flag::NX);
            }
            return (r * 2f64.powi(-k / 2)).to_bits();
        }
        let s = x.sqrt();
        let exact = (-s).mul_add(s, x) == 0.0;
        let mut loses = false;
        let rm = self.rm;
        let r = with!(p, F => {
            let d = Double::from_bits(s.to_bits() as u128);
            let r: StatusAnd<F> = d.convert_r(rm, &mut loses);
            r.value.to_bits() as u64
        });
        if loses || !exact {
            self.raise(flag::NX);
        }
        r
    }

    /// FMIN, FMAX (a NaN against a number: the number), and Zfa's FMINM, FMAXM (`m`: a NaN if either is one).
    pub fn min_max(&mut self, p: Prec, a: u64, b: u64, max: bool, m: bool) -> u64 {
        if p.is_snan(a) || p.is_snan(b) {
            self.raise(flag::NV);
        }
        match (p.is_nan(a), p.is_nan(b)) {
            (true, true) => return p.nan(),
            (true, false) | (false, true) if m => return p.nan(),
            (true, false) => return b,
            (false, true) => return a,
            _ => {}
        }
        let less = if p.is_zero(a) && p.is_zero(b) {
            p.is_neg(a) && !p.is_neg(b)
        } else {
            order_lt(p, a, b)
        };
        let a_first = if max { !less } else { less };
        if p.is_zero(a) && p.is_zero(b) && p.is_neg(a) == p.is_neg(b) {
            return a;
        }
        if a_first { a } else { b }
    }

    /// FEQ (quiet), FLT, FLE (signaling); Zfa's FLTQ, FLEQ are the quiet forms of FLT and FLE.
    pub fn compare(&mut self, p: Prec, a: u64, b: u64, c: Cmp, quiet: bool) -> bool {
        if p.is_nan(a) || p.is_nan(b) {
            if !quiet || p.is_snan(a) || p.is_snan(b) {
                self.raise(flag::NV);
            }
            return false;
        }
        let eq = (p.is_zero(a) && p.is_zero(b)) || a == b;
        match c {
            Cmp::Eq => eq,
            Cmp::Lt => !eq && order_lt(p, a, b),
            Cmp::Le => eq || order_lt(p, a, b),
        }
    }

    /// FCVT to an integer of `bits` bits (8, 16, 32, 64; 32: the result sign-extended), signed or not, in the rounding
    /// mode:
    /// saturated when out of range (a NaN as the largest), with the invalid flag.
    pub fn to_int(&mut self, p: Prec, a: u64, bits: u32, signed: bool) -> u64 {
        let (lo, hi): (i128, i128) = if signed {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        } else {
            (0, (1i128 << bits) - 1)
        };
        let out: i128 = if p.is_nan(a) {
            self.raise(flag::NV);
            hi
        } else if p.is_inf(a) {
            self.raise(flag::NV);
            if p.is_neg(a) { lo } else { hi }
        } else {
            let mut exact = false;
            let r = with!(p, F => F::from_bits(a as u128).to_i128_r(128, self.rm, &mut exact));
            let v = r.value;
            if v < lo || v > hi {
                self.raise(flag::NV);
                v.clamp(lo, hi)
            } else {
                if !exact {
                    self.raise(flag::NX);
                }
                v
            }
        };
        let u = out as u128 as u64;
        if bits == 32 {
            u as u32 as i32 as i64 as u64
        } else {
            u
        }
    }

    /// FCVT from an integer (the low `bits` bits of `v`, signed or not).
    pub fn from_int(&mut self, p: Prec, v: u64, bits: u32, signed: bool) -> u64 {
        let i: i128 = if signed {
            crate::exec::sext(v, bits) as i64 as i128
        } else if bits >= 64 {
            v as i128
        } else {
            (v & ((1 << bits) - 1)) as i128
        };
        let rm = self.rm;
        let r = with!(p, F => F::from_i128_r(i, rm).map(|x| x.to_bits() as u64));
        // (only half precision can overflow: at least 2^16)
        self.finish(
            p,
            r,
            || false,
            || (i.unsigned_abs() as f64) >= 2f64.powi(p.exp_mask() as i32 / 2 + 1),
        )
    }

    /// FCVT between formats: a NaN becomes the canonical NaN (with the invalid flag if it signals).
    pub fn convert(&mut self, from: Prec, to: Prec, a: u64) -> u64 {
        if from.is_nan(a) {
            if from.is_snan(a) {
                self.raise(flag::NV);
            }
            return to.nan();
        }
        let calc = |s: i32, rm: Round| -> StatusAnd<u64> {
            let mut loses = false;
            with!(from, A => {
                let x = scaled(A::from_bits(a as u128), s);
                with!(to, B => {
                    let r: StatusAnd<B> = x.convert_r(rm, &mut loses);
                    r.map(|v| v.to_bits() as u64)
                })
            })
        };
        let rm = self.rm;
        let r = calc(0, rm);
        let up = to.frac_bits() as i32 + 2;
        self.finish(
            to,
            r,
            || to.exp(calc(up, rm).value) < up as u64 + 1,
            // the input at least 2^(emax + 1) of the destination
            || to_f64(from, a).abs() >= 2f64.powi(to.exp_mask() as i32 / 2 + 1),
        )
    }

    /// Zfa's FROUND (no inexact flag) and FROUNDNX (`exact`: the inexact flag when the value changes).
    pub fn round_int(&mut self, p: Prec, a: u64, exact: bool) -> u64 {
        if let Some(n) = self.nans(p, &[a]) {
            return n;
        }
        let rm = self.rm;
        let r = with!(p, F => F::from_bits(a as u128).round_to_integral(rm).map(|v| v.to_bits() as u64));
        if exact && r.status.contains(Status::INEXACT) {
            self.raise(flag::NX);
        }
        r.value
    }

    /// Zfa's FCVTMOD.W.D: the double rounded toward zero, modulo 2^32, sign-extended; the invalid flag when it
    /// does not fit a signed word (NaN and infinity give 0).
    pub fn fcvtmod(&mut self, a: u64) -> u64 {
        let p = Prec::D;
        if p.is_nan(a) || p.is_inf(a) {
            self.raise(flag::NV);
            return 0;
        }
        let e = p.exp(a) as i32 - 1023;
        if e < 0 {
            if !p.is_zero(a) {
                self.raise(flag::NX);
            }
            return 0;
        }
        let m = (p.frac(a) | 1 << 52) as u128;
        // the integer part and whether a fraction was dropped
        let (int, frac) = if e >= 52 {
            let sh = (e - 52) as u32;
            (if sh >= 76 { 0 } else { m << sh }, false)
        } else {
            let sh = (52 - e) as u32;
            (m >> sh, m & ((1 << sh) - 1) != 0)
        };
        let v = if p.is_neg(a) {
            (int as i128).wrapping_neg()
        } else {
            int as i128
        };
        let fits = (-(1i128 << 31)..(1i128 << 31)).contains(&v) && e < 64;
        if !fits {
            self.raise(flag::NV);
        } else if frac {
            self.raise(flag::NX);
        }
        v as u32 as i32 as i64 as u64
    }
}

/// FCLASS: the class of `a` as one bit of ten.
pub fn classify(p: Prec, a: u64) -> u64 {
    let neg = p.is_neg(a);
    1 << if p.is_inf(a) {
        if neg { 0 } else { 7 }
    } else if p.is_nan(a) {
        if p.is_snan(a) { 8 } else { 9 }
    } else if p.is_zero(a) {
        if neg { 3 } else { 4 }
    } else if p.is_denormal(a) {
        if neg { 2 } else { 5 }
    } else if neg {
        1
    } else {
        6
    }
}

/// Zfa's FLI: the constant of table entry `k` (`rs1`), as the format's bits.
pub fn fli(p: Prec, k: u32) -> u64 {
    // (the table as doubles: entry 1 is the smallest normal of the format, 30 infinity, 31 the canonical NaN)
    const T: [f64; 32] = [
        -1.0,
        0.0,
        1.52587890625e-05,
        3.0517578125e-05,
        0.00390625,
        0.0078125,
        0.0625,
        0.125,
        0.25,
        0.3125,
        0.375,
        0.4375,
        0.5,
        0.625,
        0.75,
        0.875,
        1.0,
        1.25,
        1.5,
        1.75,
        2.0,
        2.5,
        3.0,
        4.0,
        8.0,
        16.0,
        128.0,
        256.0,
        32768.0,
        65536.0,
        f64::INFINITY,
        0.0,
    ];
    match k {
        1 => p.min_normal(),
        30 => p.inf(false),
        31 => p.nan(),
        _ => {
            let d = T[k as usize];
            let mut loses = false;
            with!(p, F => {
                let x = Double::from_bits(d.to_bits() as u128);
                // (exact in every format, but half precision's 2^16, which rounds to infinity)
                let r: StatusAnd<F> = x.convert_r(Round::NearestTiesToEven, &mut loses);
                r.value.to_bits() as u64
            })
        }
    }
}

/// Whether `a < b` (numbers, not both zero).
fn order_lt(p: Prec, a: u64, b: u64) -> bool {
    let key = |v: u64| -> i128 {
        let m = (v & !p.sign() & p.mask()) as i128;
        if p.is_neg(v) { -m } else { m }
    };
    key(a) < key(b)
}

fn to_f64(p: Prec, a: u64) -> f64 {
    let mut loses = false;
    with!(p, F => {
        let x = F::from_bits(a as u128);
        let d: StatusAnd<Double> = x.convert_r(Round::NearestTiesToEven, &mut loses);
        f64::from_bits(d.value.to_bits() as u64)
    })
}

fn next_up(x: f64) -> f64 {
    f64::from_bits(if x >= 0.0 {
        x.to_bits() + 1
    } else {
        x.to_bits() - 1
    })
}

fn next_down(x: f64) -> f64 {
    f64::from_bits(if x > 0.0 {
        x.to_bits() - 1
    } else {
        x.to_bits() + 1
    })
}
