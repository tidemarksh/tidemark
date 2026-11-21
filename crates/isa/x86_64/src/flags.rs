//! The lazy flags model the instruction semantics are written in: the last flag-producing operation is recorded,
//! and the flags are computed only when consumed. A backend may evaluate the record at once or carry it.

/// Lazy flags: the last flag-producing operation is recorded as (kind, size, a, b, r[, extra]) and the flags are
/// computed only when consumed. `Explicit` means `fr` holds the materialized RFLAGS bits (CF PF AF ZF SF OF).
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlagKind {
    Explicit = 0,
    Add = 1,
    /// add with carry-in: extra = carry-in (0/1)
    Adc = 2,
    Sub = 3,
    /// sub with borrow-in: extra = borrow-in (0/1)
    Sbb = 4,
    /// and/or/xor/test: CF=OF=0, AF=0
    Logic = 5,
    /// inc/dec: CF preserved in extra
    Inc = 6,
    Dec = 7,
    /// shl/sal by count b (1..), a = operand before shift
    Shl = 8,
    Shr = 9,
    Sar = 10,
    /// mul/imul: CF=OF=extra (0/1), SF/ZF/PF from r, AF=0 (undefined on hardware)
    Mul = 11,
}

pub const CF: u64 = 1 << 0;
pub const PF: u64 = 1 << 2;
pub const AF: u64 = 1 << 4;
pub const ZF: u64 = 1 << 6;
pub const SF: u64 = 1 << 7;
pub const DF: u64 = 1 << 10;
pub const OF: u64 = 1 << 11;
pub const ARITH_FLAGS: u64 = CF | PF | AF | ZF | SF | OF;

#[inline]
pub fn mask(size: u32) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}
#[inline]
pub fn sign_bit(size: u32) -> u64 {
    1u64 << (size * 8 - 1)
}
#[inline]
fn parity(r: u64) -> u64 {
    if (r as u8).count_ones() % 2 == 0 {
        PF
    } else {
        0
    }
}

/// Materialize the arithmetic flags (CF PF AF ZF SF OF) from a lazy record.
pub fn materialize(kind: u32, size: u32, a: u64, b: u64, r: u64, extra: u64) -> u64 {
    let m = mask(size);
    let s = sign_bit(size);
    let (a, b, r) = (a & m, b & m, r & m);
    let zs = |r: u64| (if r == 0 { ZF } else { 0 }) | (if r & s != 0 { SF } else { 0 }) | parity(r);
    match kind {
        0 => r & ARITH_FLAGS,
        1 | 2 => {
            let cin = if kind == 2 { extra & 1 } else { 0 };
            let cf = if r < a || (cin == 1 && r == a) { CF } else { 0 };
            let of = if (a ^ r) & (b ^ r) & s != 0 { OF } else { 0 };
            let af = (a ^ b ^ r) & 0x10;
            cf | of | af | zs(r)
        }
        3 | 4 => {
            let bin = if kind == 4 { extra & 1 } else { 0 };
            let cf = if a < b || (bin == 1 && a == b) { CF } else { 0 };
            let of = if (a ^ b) & (a ^ r) & s != 0 { OF } else { 0 };
            let af = (a ^ b ^ r) & 0x10;
            cf | of | af | zs(r)
        }
        5 => zs(r),
        6 => {
            let of = if r == s { OF } else { 0 };
            let af = if r & 0xf == 0 { AF } else { 0 };
            (extra & CF) | of | af | zs(r)
        }
        7 => {
            let of = if r == s - 1 { OF } else { 0 };
            let af = if r & 0xf == 0xf { AF } else { 0 };
            (extra & CF) | of | af | zs(r)
        }
        8 => {
            // shl by count c (1..=size*8): CF = last bit shifted out; OF (count 1) = MSB(r) xor CF
            let c = b as u32;
            let cf = if c <= size * 8 && c > 0 && (a >> (size * 8 - c)) & 1 == 1 {
                CF
            } else {
                0
            };
            let of = if ((r & s != 0) as u64 ^ (cf != 0) as u64) != 0 {
                OF
            } else {
                0
            };
            cf | of | zs(r)
        }
        9 => {
            let c = b as u32;
            let cf = if c > 0 && c <= size * 8 && (a >> (c - 1)) & 1 == 1 {
                CF
            } else {
                0
            };
            // defined for count 1: the sign change, MSB(a) xor MSB(r) (shr: MSB(r) = 0, so MSB(a); shrd: the bit
            // shifted in from the source)
            let of = if (a ^ r) & s != 0 { OF } else { 0 };
            cf | of | zs(r)
        }
        10 => {
            let c = b as u32;
            let sa = if a & s != 0 { a | !m } else { a };
            let cf = if c > 0 && (((sa as i64) >> (c.min(63) - 1)) & 1) == 1 {
                CF
            } else {
                0
            };
            cf | zs(r)
        }
        11 => {
            let co = if extra & 1 == 1 { CF | OF } else { 0 };
            co | zs(r)
        }
        _ => 0,
    }
}
