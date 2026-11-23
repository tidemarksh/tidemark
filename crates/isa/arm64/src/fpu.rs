//! Floating-point arithmetic as the Arm architecture defines it (DDI 0487, the FP pseudocode: FPRound,
//! FPProcessNaN(s), FPMulAdd, FPCompare, FPToFixed, FixedToFP, FPRecipEstimate, FPRSqrtEstimate, ...), on half,
//! single and double precision values held as bits.
//!
//! The arithmetic itself is `rustc_apfloat`'s (IEEE 754, every rounding mode, the exception flags); the Arm rules
//! are added around it: the propagation of NaNs and the default NaN (FPCR.DN), flushing to zero (FPCR.FZ), tininess
//! detected before rounding, the cumulative flags of FPSR.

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
    pub fn bytes(self) -> u32 {
        self.bits() / 8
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
    pub fn quiet(self, v: u64) -> u64 {
        v | 1 << (self.frac_bits() - 1)
    }
    pub fn default_nan(self) -> u64 {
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
}

/// FPSR's cumulative exception flags.
pub mod flag {
    pub const IOC: u32 = 1 << 0;
    pub const DZC: u32 = 1 << 1;
    pub const OFC: u32 = 1 << 2;
    pub const UFC: u32 = 1 << 3;
    pub const IXC: u32 = 1 << 4;
    pub const IDC: u32 = 1 << 7;
    /// saturation (Advanced SIMD)
    pub const QC: u32 = 1 << 27;
}

/// A rounding mode as FPCR.RMode and the instructions name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rm {
    Nearest,
    PlusInf,
    MinusInf,
    Zero,
    /// ties away from zero (FRINTA, FCVTA*)
    Away,
}

impl Rm {
    fn round(self) -> Round {
        match self {
            Rm::Nearest => Round::NearestTiesToEven,
            Rm::PlusInf => Round::TowardPositive,
            Rm::MinusInf => Round::TowardNegative,
            Rm::Zero => Round::TowardZero,
            Rm::Away => Round::NearestTiesToAway,
        }
    }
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

/// The floating-point unit's control (FPCR) and its accumulated flags (FPSR).
pub struct Fpu {
    pub fpcr: u32,
    pub fpsr: u32,
}

impl Fpu {
    pub fn new(fpcr: u32, fpsr: u32) -> Fpu {
        Fpu { fpcr, fpsr }
    }
    /// FPCR.RMode
    pub fn rmode(&self) -> Rm {
        match self.fpcr >> 22 & 3 {
            0 => Rm::Nearest,
            1 => Rm::PlusInf,
            2 => Rm::MinusInf,
            _ => Rm::Zero,
        }
    }
    fn fz(&self, p: Prec) -> bool {
        // (half precision follows FPCR.FZ16, which this processor, without FP16 arithmetic, does not have)
        p != Prec::H && self.fpcr >> 24 & 1 != 0
    }
    fn dn(&self) -> bool {
        self.fpcr >> 25 & 1 != 0
    }
    pub fn raise(&mut self, f: u32) {
        self.fpsr |= f;
    }

    /// An input as the operation sees it: a denormal is zero under FPCR.FZ (and says so in IDC).
    pub fn input(&mut self, p: Prec, v: u64) -> u64 {
        if self.fz(p) && p.is_denormal(v) {
            self.raise(flag::IDC);
            return p.zero(p.is_neg(v));
        }
        v
    }

    /// FPProcessNaN: a signaling NaN is quieted (IOC); the default NaN under FPCR.DN.
    pub fn process_nan(&mut self, p: Prec, v: u64) -> u64 {
        if p.is_snan(v) {
            self.raise(flag::IOC);
        }
        if self.dn() {
            p.default_nan()
        } else {
            p.quiet(v)
        }
    }

    /// FPProcessNaNs (and its three-operand form): the first signaling NaN, else the first quiet one.
    pub fn process_nans(&mut self, p: Prec, ops: &[u64]) -> Option<u64> {
        if let Some(&v) = ops.iter().find(|v| p.is_snan(**v)) {
            return Some(self.process_nan(p, v));
        }
        ops.iter()
            .find(|v| p.is_nan(**v))
            .map(|&v| self.process_nan(p, v))
    }

    /// The flags and result of an operation done by apfloat, with Arm's rules: an invalid operation gives the
    /// default NaN; tininess is detected before rounding (`tiny`: the exact result is below the smallest normal);
    /// under FPCR.FZ a tiny result is zero.
    fn finish(&mut self, p: Prec, r: StatusAnd<u64>, tiny: impl FnOnce() -> bool) -> u64 {
        self.finish_o(p, r, tiny, || false)
    }

    /// [`Fpu::finish`] with the overflow decision (`overflowed`: the exact result is at least 2^(emax + 1)) for a
    /// largest finite result: apfloat reports no overflow when the rounding mode keeps the result finite.
    fn finish_o(
        &mut self,
        p: Prec,
        r: StatusAnd<u64>,
        tiny: impl FnOnce() -> bool,
        overflowed: impl FnOnce() -> bool,
    ) -> u64 {
        let mut v = r.value;
        let mut s = r.status;
        if p.is_nan(v) {
            v = p.default_nan();
        }
        if v & !p.sign() == p.max_normal(false)
            && s.contains(Status::INEXACT)
            && !s.contains(Status::OVERFLOW)
            && overflowed()
        {
            s |= Status::OVERFLOW;
        }
        let maybe_tiny = !p.is_nan(v)
            && (p.is_denormal(v)
                || (v & !p.sign() == p.min_normal() && s.contains(Status::INEXACT))
                || (p.is_zero(v) && s.contains(Status::UNDERFLOW)));
        if maybe_tiny {
            let t = s.contains(Status::UNDERFLOW) || tiny();
            if t && self.fz(p) {
                self.raise(flag::UFC);
                return p.zero(p.is_neg(v));
            }
            if t && s.contains(Status::INEXACT) {
                s |= Status::UNDERFLOW;
            } else {
                s &= !Status::UNDERFLOW;
            }
        }
        let mut f = 0;
        if s.contains(Status::INVALID_OP) {
            f |= flag::IOC;
        }
        if s.contains(Status::DIV_BY_ZERO) {
            f |= flag::DZC;
        }
        if s.contains(Status::OVERFLOW) {
            f |= flag::OFC;
        }
        if s.contains(Status::UNDERFLOW) {
            f |= flag::UFC;
        }
        if s.contains(Status::INEXACT) {
            f |= flag::IXC;
        }
        self.raise(f);
        v
    }

    /// FPAdd, FPSub, FPMul, FPDiv.
    pub fn op(&mut self, op: Op, p: Prec, a: u64, b: u64) -> u64 {
        let a = self.input(p, a);
        let b = self.input(p, b);
        if let Some(n) = self.process_nans(p, &[a, b]) {
            return n;
        }
        let rm = self.rmode().round();
        let calc = |rm: Round| -> StatusAnd<u64> {
            with!(p, F => {
                let x = F::from_bits(a as u128);
                let y = F::from_bits(b as u128);
                let r = match op {
                    Op::Add => x.add_r(y, rm),
                    Op::Sub => x.sub_r(y, rm),
                    Op::Mul => x.mul_r(y, rm),
                    Op::Div => x.div_r(y, rm),
                };
                r.map(|v| v.to_bits() as u64)
            })
        };
        let r = calc(rm);
        let big = |v: u64| !p.is_nan(v) && p.exp(v) >= p.exp_mask() - 1;
        self.finish_o(
            p,
            r,
            || p.is_denormal(calc(Round::TowardZero).value) || p.is_zero(calc(Round::TowardZero).value),
            || {
                with!(p, F => {
                    let x = F::from_bits(a as u128);
                    let y = F::from_bits(b as u128);
                    let half = |v: F| if v.is_normal() { v.scalbn(-1) } else { v };
                    let r = match op {
                        Op::Add => half(x).add_r(half(y), Round::TowardZero),
                        Op::Sub => half(x).sub_r(half(y), Round::TowardZero),
                        Op::Mul => if x.is_normal() { half(x).mul_r(y, Round::TowardZero) } else { x.mul_r(half(y), Round::TowardZero) },
                        Op::Div => half(x).div_r(y, Round::TowardZero),
                    };
                    big(r.value.to_bits() as u64)
                })
            },
        )
    }

    /// FPMulAdd: `addend + a * b`, fused.
    pub fn mul_add(&mut self, p: Prec, addend: u64, a: u64, b: u64) -> u64 {
        let c = self.input(p, addend);
        let a = self.input(p, a);
        let b = self.input(p, b);
        let inf_zero = (p.is_inf(a) && p.is_zero(b)) || (p.is_zero(a) && p.is_inf(b));
        // a quiet NaN addend with infinity times zero is an invalid operation (the default NaN)
        if p.is_nan(c) && !p.is_snan(c) && !p.is_snan(a) && !p.is_snan(b) && inf_zero {
            self.raise(flag::IOC);
            return p.default_nan();
        }
        if let Some(n) = self.process_nans(p, &[c, a, b]) {
            return n;
        }
        let rm = self.rmode().round();
        let calc = |rm: Round| -> StatusAnd<u64> {
            with!(p, F => {
                let x = F::from_bits(a as u128);
                let y = F::from_bits(b as u128);
                let z = F::from_bits(c as u128);
                x.mul_add_r(y, z, rm).map(|v| v.to_bits() as u64)
            })
        };
        let r = calc(rm);
        self.finish_o(
            p,
            r,
            || {
                let t = calc(Round::TowardZero).value;
                p.is_denormal(t) || p.is_zero(t)
            },
            || {
                with!(p, F => {
                    let x = F::from_bits(a as u128);
                    let y = F::from_bits(b as u128);
                    let z = F::from_bits(c as u128);
                    let half = |v: F| if v.is_normal() { v.scalbn(-1) } else { v };
                    let (x, y) = if x.is_normal() { (half(x), y) } else { (x, half(y)) };
                    let r = x.mul_add_r(y, half(z), Round::TowardZero).value.to_bits() as u64;
                    !p.is_nan(r) && p.exp(r) >= p.exp_mask() - 1
                })
            },
        )
    }

    /// FPMax, FPMin (`max`), and their NaN-avoiding forms FPMaxNum, FPMinNum (`num`).
    pub fn max_min(&mut self, p: Prec, a: u64, b: u64, max: bool, num: bool) -> u64 {
        let mut a = self.input(p, a);
        let mut b = self.input(p, b);
        if num {
            // a quiet NaN against a number: the number
            let qa = p.is_nan(a) && !p.is_snan(a);
            let qb = p.is_nan(b) && !p.is_snan(b);
            if qa && !p.is_nan(b) {
                a = p.inf(max);
            } else if qb && !p.is_nan(a) {
                b = p.inf(max);
            }
        }
        if let Some(n) = self.process_nans(p, &[a, b]) {
            return n;
        }
        let ord = self.order(p, a, b);
        // (-0 is below +0 here)
        let a_first = match ord {
            std::cmp::Ordering::Greater => max,
            std::cmp::Ordering::Less => !max,
            std::cmp::Ordering::Equal => {
                if max {
                    !p.is_neg(a)
                } else {
                    p.is_neg(a)
                }
            }
        };
        if a_first { a } else { b }
    }

    /// The order of two numbers (no NaN).
    fn order(&self, p: Prec, a: u64, b: u64) -> std::cmp::Ordering {
        if p.is_zero(a) && p.is_zero(b) {
            return std::cmp::Ordering::Equal;
        }
        let key = |v: u64| -> i128 {
            let m = (v & !p.sign() & p.mask()) as i128;
            if p.is_neg(v) { -m } else { m }
        };
        key(a).cmp(&key(b))
    }

    /// FPCompare: NZCV (bits 31..28). `signal`: FCMPE, a quiet NaN is an invalid operation too.
    pub fn compare(&mut self, p: Prec, a: u64, b: u64, signal: bool) -> u32 {
        let a = self.input(p, a);
        let b = self.input(p, b);
        if p.is_nan(a) || p.is_nan(b) {
            if signal || p.is_snan(a) || p.is_snan(b) {
                self.raise(flag::IOC);
            }
            return 0x3000_0000;
        }
        match self.order(p, a, b) {
            std::cmp::Ordering::Equal => 0x6000_0000,
            std::cmp::Ordering::Less => 0x8000_0000,
            std::cmp::Ordering::Greater => 0x2000_0000,
        }
    }

    /// The vector comparisons: equal (quiet), greater or equal, greater (signaling); `abs`: of the magnitudes.
    pub fn cmp_mask(&mut self, p: Prec, a: u64, b: u64, kind: CmpKind, abs: bool) -> bool {
        let mut a = self.input(p, a);
        let mut b = self.input(p, b);
        if abs {
            if !p.is_nan(a) {
                a &= !p.sign();
            }
            if !p.is_nan(b) {
                b &= !p.sign();
            }
        }
        if p.is_nan(a) || p.is_nan(b) {
            if kind != CmpKind::Eq || p.is_snan(a) || p.is_snan(b) {
                self.raise(flag::IOC);
            }
            return false;
        }
        let o = self.order(p, a, b);
        match kind {
            CmpKind::Eq => o == std::cmp::Ordering::Equal,
            CmpKind::Ge => o != std::cmp::Ordering::Less,
            CmpKind::Gt => o == std::cmp::Ordering::Greater,
        }
    }

    /// FPSqrt.
    pub fn sqrt(&mut self, p: Prec, a: u64) -> u64 {
        let a = self.input(p, a);
        if p.is_nan(a) {
            return self.process_nan(p, a);
        }
        if p.is_zero(a) {
            return a;
        }
        if p.is_neg(a) {
            self.raise(flag::IOC);
            return p.default_nan();
        }
        if p.is_inf(a) {
            return a;
        }
        let rm = self.rmode().round();
        // the exact value as a double (exact for every format), its square root rounded to nearest, then to the
        // format in the rounding mode; for doubles the residual decides the directed roundings
        let x = to_f64(p, a);
        let s = x.sqrt();
        if p == Prec::D {
            // (scaled by an even power of two, so that the residual x - s * s cannot underflow; the square root
            // scales by half that power, exactly)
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
            let inexact = e != 0.0;
            match rm {
                Round::TowardPositive if e > 0.0 => r = next_up(r),
                Round::TowardNegative | Round::TowardZero if e < 0.0 => r = next_down(r),
                _ => {}
            }
            if inexact {
                self.raise(flag::IXC);
            }
            let _ = s;
            return (r * 2f64.powi(-k / 2)).to_bits();
        }
        let exact = (-s).mul_add(s, x) == 0.0;
        let mut loses = false;
        let r = with!(p, F => {
            let d = Double::from_bits(s.to_bits() as u128);
            let r: StatusAnd<F> = d.convert_r(rm, &mut loses);
            r.value.to_bits() as u64
        });
        if loses || !exact {
            self.raise(flag::IXC);
        }
        r
    }

    /// FPRoundInt: to an integral value in `rm`; `exact`: FRINTX, inexactness is reported.
    pub fn round_int(&mut self, p: Prec, a: u64, rm: Rm, exact: bool) -> u64 {
        let a = self.input(p, a);
        if p.is_nan(a) {
            return self.process_nan(p, a);
        }
        let r = with!(p, F => F::from_bits(a as u128).round_to_integral(rm.round()).map(|v| v.to_bits() as u64));
        if exact && r.status.contains(Status::INEXACT) {
            self.raise(flag::IXC);
        }
        r.value
    }

    /// FPConvert between formats.
    pub fn convert(&mut self, from: Prec, to: Prec, a: u64) -> u64 {
        let a = self.input(from, a);
        if from.is_nan(a) {
            if from.is_snan(a) {
                self.raise(flag::IOC);
            }
            if self.dn() {
                return to.default_nan();
            }
            // the sign and the top of the fraction, quieted
            let sign = from.is_neg(a);
            let frac = from.frac(a);
            let f = if to.frac_bits() >= from.frac_bits() {
                frac << (to.frac_bits() - from.frac_bits())
            } else {
                frac >> (from.frac_bits() - to.frac_bits())
            };
            return to.quiet(to.inf(sign) | f);
        }
        let rm = self.rmode().round();
        let calc = |rm: Round| -> StatusAnd<u64> {
            let mut loses = false;
            with!(from, A => {
                let x = A::from_bits(a as u128);
                with!(to, B => {
                    let r: StatusAnd<B> = x.convert_r(rm, &mut loses);
                    r.map(|v| v.to_bits() as u64)
                })
            })
        };
        let r = calc(rm);
        self.finish_o(
            to,
            r,
            || {
                let t = calc(Round::TowardZero).value;
                to.is_denormal(t) || to.is_zero(t)
            },
            // the input at least 2^(emax + 1) of the destination
            || to_f64(from, a).abs() >= 2f64.powi(to.exp_mask() as i32 / 2 + 1),
        )
    }

    /// FPToFixed: `a * 2^fbits` to a signed or unsigned integer of `bits` bits in `rm`, saturating.
    pub fn to_fixed(
        &mut self,
        p: Prec,
        a: u64,
        fbits: u32,
        bits: u32,
        unsigned: bool,
        rm: Rm,
    ) -> u64 {
        let a = self.input(p, a);
        if p.is_nan(a) {
            self.raise(flag::IOC);
            return 0;
        }
        let mut exact = false;
        let r = with!(p, F => {
            let x = F::from_bits(a as u128);
            let x = x.scalbn(fbits as i32);
            x.to_i128_r(128, rm.round(), &mut exact)
        });
        let v = r.value;
        let (lo, hi): (i128, i128) = if unsigned {
            (0, (1i128 << bits) - 1)
        } else {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        };
        let out = if p.is_inf(a) || v < lo || v > hi {
            self.raise(flag::IOC);
            if p.is_inf(a) {
                if p.is_neg(a) { lo } else { hi }
            } else {
                v.clamp(lo, hi)
            }
        } else {
            if !exact {
                self.raise(flag::IXC);
            }
            v
        };
        (out as u128 as u64)
            & if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            }
    }

    /// FixedToFP: the `bits`-bit integer `v` (signed or unsigned) divided by `2^fbits`, in the current mode.
    pub fn from_fixed(&mut self, p: Prec, v: u64, fbits: u32, bits: u32, unsigned: bool) -> u64 {
        let m = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let v = v & m;
        let i: i128 = if unsigned {
            v as i128
        } else {
            let s = 64 - bits;
            (((v << s) as i64) >> s) as i128
        };
        let rm = self.rmode().round();
        let r = with!(p, F => {
            let r = F::from_i128_r(i, rm);
            r.map(|x| x.scalbn(-(fbits as i32)).to_bits() as u64)
        });
        self.finish(p, r, || false)
    }
}

impl Fpu {
    /// FPMulX: as FPMul, but infinity times zero is two (of the sign of the product).
    pub fn mulx(&mut self, p: Prec, a: u64, b: u64) -> u64 {
        let a = self.input(p, a);
        let b = self.input(p, b);
        if let Some(n) = self.process_nans(p, &[a, b]) {
            return n;
        }
        if (p.is_inf(a) && p.is_zero(b)) || (p.is_zero(a) && p.is_inf(b)) {
            return two(p)
                | if p.is_neg(a) != p.is_neg(b) {
                    p.sign()
                } else {
                    0
                };
        }
        self.op(Op::Mul, p, a, b)
    }

    /// FPRecipStepFused (FRECPS): `2 - a * b`, fused.
    pub fn recip_step(&mut self, p: Prec, a: u64, b: u64) -> u64 {
        let a = self.input(p, a) ^ p.sign();
        let b = self.input(p, b);
        if let Some(n) = self.process_nans(p, &[a, b]) {
            return n;
        }
        if (p.is_inf(a) && p.is_zero(b)) || (p.is_zero(a) && p.is_inf(b)) {
            return two(p);
        }
        self.mul_add(p, two(p), a, b)
    }

    /// FPRSqrtStepFused (FRSQRTS): `(3 - a * b) / 2`, fused.
    pub fn rsqrt_step(&mut self, p: Prec, a: u64, b: u64) -> u64 {
        let a = self.input(p, a) ^ p.sign();
        let b = self.input(p, b);
        if let Some(n) = self.process_nans(p, &[a, b]) {
            return n;
        }
        if (p.is_inf(a) && p.is_zero(b)) || (p.is_zero(a) && p.is_inf(b)) {
            return one_point_five(p);
        }
        let rm = self.rmode().round();
        let calc = |rm: Round| -> StatusAnd<u64> {
            with!(p, F => {
                let x = F::from_bits(a as u128);
                let y = F::from_bits(b as u128);
                let three = F::from_bits(three(p) as u128);
                // (3 + a * b) / 2 with one rounding: the product and sum scaled down first, which is exact
                x.mul_add_r(y.scalbn(-1), three.scalbn(-1), rm).map(|v| v.to_bits() as u64)
            })
        };
        let r = calc(rm);
        self.finish_o(
            p,
            r,
            || {
                let t = calc(Round::TowardZero).value;
                p.is_denormal(t) || p.is_zero(t)
            },
            || {
                // half the exact result, a * (b / 4) + 3 / 4, rounded toward zero, reaching 2^emax
                with!(p, F => {
                    let x = F::from_bits(a as u128);
                    let y = F::from_bits(b as u128);
                    let three = F::from_bits(three(p) as u128);
                    let r = x.mul_add_r(y.scalbn(-2), three.scalbn(-2), Round::TowardZero).value.to_bits() as u64;
                    !p.is_nan(r) && p.exp(r) >= p.exp_mask() - 1
                })
            },
        )
    }

    /// FPRecipEstimate (FRECPE).
    pub fn recip_estimate(&mut self, p: Prec, a: u64) -> u64 {
        let a = self.input(p, a);
        let neg = p.is_neg(a);
        if p.is_nan(a) {
            return self.process_nan(p, a);
        }
        if p.is_inf(a) {
            return p.zero(neg);
        }
        if p.is_zero(a) {
            self.raise(flag::DZC);
            return p.inf(neg);
        }
        let (fb, bias) = (p.frac_bits(), (p.exp_mask() >> 1) as i64);
        let exp = p.exp(a) as i64;
        let frac = p.frac(a);
        // |a| below 2^-(bias + 1): the result overflows
        let tiny = exp == 0 && frac >> (fb - 2) == 0;
        if tiny {
            let to_inf = match self.rmode() {
                Rm::Nearest | Rm::Away => true,
                Rm::PlusInf => !neg,
                Rm::MinusInf => neg,
                Rm::Zero => false,
            };
            self.raise(flag::OFC | flag::IXC);
            return if to_inf {
                p.inf(neg)
            } else {
                p.max_normal(neg)
            };
        }
        if self.fz(p) && exp >= 2 * bias - 1 {
            self.raise(flag::UFC);
            return p.zero(neg);
        }
        // the fraction as 52 bits, scaled to [0.5, 1) in steps of 1/512
        let mut fraction = frac << (52 - fb);
        let mut e = exp;
        if e == 0 {
            if fraction >> 51 & 1 == 0 {
                e = -1;
                fraction = (fraction << 2) & ((1 << 52) - 1);
            } else {
                fraction = (fraction << 1) & ((1 << 52) - 1);
            }
        }
        let scaled = (1 << 8) | (fraction >> 44) as u32;
        let mut result_exp = 2 * bias - 1 - e;
        let estimate = recip_estimate(scaled) as u64;
        let mut f = (estimate & 0xff) << 44;
        if result_exp == 0 {
            f = (1 << 51) | (f >> 1);
        } else if result_exp == -1 {
            f = (1 << 50) | (f >> 2);
            result_exp = 0;
        }
        let sign = if neg { p.sign() } else { 0 };
        sign | ((result_exp as u64) << fb) | (f >> (52 - fb))
    }

    /// FPRSqrtEstimate (FRSQRTE).
    pub fn rsqrt_estimate(&mut self, p: Prec, a: u64) -> u64 {
        let a = self.input(p, a);
        let neg = p.is_neg(a);
        if p.is_nan(a) {
            return self.process_nan(p, a);
        }
        if p.is_zero(a) {
            self.raise(flag::DZC);
            return p.inf(neg);
        }
        if neg {
            self.raise(flag::IOC);
            return p.default_nan();
        }
        if p.is_inf(a) {
            return 0;
        }
        let fb = p.frac_bits();
        let bias = (p.exp_mask() >> 1) as i64;
        let mut e = p.exp(a) as i64;
        let mut fraction = p.frac(a) << (52 - fb);
        if e == 0 {
            while fraction >> 51 & 1 == 0 {
                fraction = (fraction << 1) & ((1 << 52) - 1);
                e -= 1;
            }
            fraction = (fraction << 1) & ((1 << 52) - 1);
        }
        let scaled = if e & 1 == 0 {
            (1 << 8) | (fraction >> 44) as u32
        } else {
            (1 << 7) | (fraction >> 45) as u32
        };
        // ((3 * bias) - 1 - e) / 2, as the pseudocode's 380 - exp (single) and 3068 - exp (double), halved
        let result_exp = ((3 * bias - 1) - e).div_euclid(2);
        let estimate = rsqrt_estimate(scaled) as u64;
        ((result_exp as u64) << fb) | ((estimate & 0xff) << (fb - 8))
    }

    /// FPRecpX (FRECPX): the reciprocal's exponent.
    pub fn recpx(&mut self, p: Prec, a: u64) -> u64 {
        let a = self.input(p, a);
        if p.is_nan(a) {
            return self.process_nan(p, a);
        }
        let sign = a & p.sign();
        let exp = p.exp(a);
        let e = if exp == 0 {
            p.exp_mask() - 1
        } else {
            !exp & p.exp_mask()
        };
        sign | (e << p.frac_bits())
    }

    /// FCVTXN: double to single with rounding to odd.
    pub fn convert_odd(&mut self, a: u64) -> u64 {
        let saved = self.fpcr;
        self.fpcr = (self.fpcr & !(3 << 22)) | (3 << 22);
        let before = self.fpsr;
        self.fpsr = 0;
        let r = self.convert(Prec::D, Prec::S, a);
        let raised = self.fpsr;
        self.fpcr = saved;
        self.fpsr = before | raised;
        if raised & flag::IXC != 0 && !Prec::S.is_nan(r) && !Prec::S.is_inf(r) {
            r | 1
        } else {
            r
        }
    }
}

fn two(p: Prec) -> u64 {
    match p {
        Prec::H => 0x4000,
        Prec::S => 0x4000_0000,
        Prec::D => 0x4000_0000_0000_0000,
    }
}

fn three(p: Prec) -> u64 {
    match p {
        Prec::H => 0x4200,
        Prec::S => 0x4040_0000,
        Prec::D => 0x4008_0000_0000_0000,
    }
}

fn one_point_five(p: Prec) -> u64 {
    match p {
        Prec::H => 0x3e00,
        Prec::S => 0x3fc0_0000,
        Prec::D => 0x3ff8_0000_0000_0000,
    }
}

/// RecipEstimate: `a` in 256..511 (a fixed-point number in [0.5, 1)) to its reciprocal in 256..511 ([1, 2)).
pub fn recip_estimate(a: u32) -> u32 {
    let a = a * 2 + 1;
    let b = (1u32 << 19) / a;
    b.div_ceil(2)
}

/// RecipSqrtEstimate: `a` in 128..511 to its reciprocal square root in 256..511.
pub fn rsqrt_estimate(a: u32) -> u32 {
    let a = if a < 256 {
        a * 2 + 1
    } else {
        ((a >> 1) << 1) * 2 + 2
    } as u64;
    let mut b: u64 = 512;
    while a * (b + 1) * (b + 1) < (1 << 28) {
        b += 1;
    }
    b.div_ceil(2) as u32
}

/// The vector comparisons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpKind {
    Eq,
    Ge,
    Gt,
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
