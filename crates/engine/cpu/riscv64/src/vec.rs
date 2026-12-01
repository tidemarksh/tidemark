//! The vector extension (V, with VLEN 128, and Zvbb, Zvfhmin): the configuration (vsetvl), the loads and stores
//! (unit-stride, strided, indexed, segments, whole registers, masks, fault-only-first), the integer, fixed-point and
//! floating-point arithmetic, the reductions, the mask instructions and the permutations, as functions of an
//! [`ArchState`] and the memory.
//!
//! Tail and masked-off elements are left undisturbed (both policies allow it, and QEMU does it by default). An
//! encoding the specification reserves raises an illegal instruction (Ssstrict). The arithmetic of floating-point
//! elements is [`crate::fpu`]'s.

use rustc_apfloat::Round;

use crate::arch::{ArchState, VILL, sstatus};
use crate::exc::Exception;
use crate::fpu::{self, Cmp, Fpu, Op, Prec};
use crate::mem::Memory;
use crate::sys::Sys;

/// VLEN in bits and bytes.
pub const VLEN: u64 = 128;
pub const VLENB: usize = 16;
/// ELEN.
const ELEN_LOG: i32 = 3;

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Whether `i` is a vector instruction: OP-V, or LOAD-FP and STORE-FP with a vector width.
pub fn is_vector(i: u32) -> bool {
    match i & 0x7f {
        0x57 => true,
        0x07 | 0x27 => matches!(bits(i, 14, 12), 0 | 5 | 6 | 7),
        _ => false,
    }
}

/// The 32 registers as one array of bytes (a register group is consecutive registers, so element `k` of a group is
/// at the group's first byte plus `k` times its size).
struct Regs([u8; 32 * VLENB]);

impl Regs {
    fn of(st: &ArchState) -> Regs {
        let mut b = [0u8; 32 * VLENB];
        for (r, v) in st.v.iter().enumerate() {
            b[r * VLENB..(r + 1) * VLENB].copy_from_slice(&v.to_le_bytes());
        }
        Regs(b)
    }
    fn put(&self, st: &mut ArchState) {
        for (r, v) in st.v.iter_mut().enumerate() {
            *v = u128::from_le_bytes(self.0[r * VLENB..(r + 1) * VLENB].try_into().unwrap());
        }
    }
    /// Element `k` of `eew` bytes of the group at `reg` (zero-extended).
    fn get(&self, reg: u32, k: u64, eew: u32) -> u64 {
        let at = reg as usize * VLENB + k as usize * eew as usize;
        let mut b = [0u8; 8];
        let n = eew as usize;
        if at + n <= self.0.len() {
            b[..n].copy_from_slice(&self.0[at..at + n]);
        }
        u64::from_le_bytes(b)
    }
    fn set(&mut self, reg: u32, k: u64, eew: u32, v: u64) {
        let at = reg as usize * VLENB + k as usize * eew as usize;
        let n = eew as usize;
        if at + n <= self.0.len() {
            self.0[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        }
    }
    /// Bit `k` of the mask in register `reg`.
    fn bit(&self, reg: u32, k: u64) -> bool {
        let at = reg as usize * VLENB + (k / 8) as usize;
        at < self.0.len() && self.0[at] >> (k % 8) & 1 != 0
    }
    fn set_bit(&mut self, reg: u32, k: u64, b: bool) {
        let at = reg as usize * VLENB + (k / 8) as usize;
        if at < self.0.len() {
            let m = 1 << (k % 8);
            if b {
                self.0[at] |= m;
            } else {
                self.0[at] &= !m;
            }
        }
    }
}

/// `vtype`, decoded.
#[derive(Clone, Copy, Debug)]
struct Cfg {
    /// SEW and LMUL as log2 (SEW in bytes: 0..=3; LMUL: -3..=3)
    sew_log: i32,
    lmul_log: i32,
    vl: u64,
    vstart: u64,
}

impl Cfg {
    fn sew(&self) -> u32 {
        1 << self.sew_log
    }
    fn sew_bits(&self) -> u32 {
        8 << self.sew_log
    }
    fn vlmax(&self) -> u64 {
        vlmax(self.sew_log, self.lmul_log)
    }
}

/// VLMAX = LMUL * VLEN / SEW.
pub fn vlmax(sew_log: i32, lmul_log: i32) -> u64 {
    let s = 7 + lmul_log - (3 + sew_log);
    if s >= 0 { 1 << s } else { 0 }
}

/// The SEW (log2 of its bytes) and LMUL (log2) of a `vtype` value; `None` if the processor does not support it
/// (`vill`).
pub fn decode_vtype(v: u64) -> Option<(i32, i32)> {
    if v & VILL != 0 || v >> 8 != 0 {
        return None;
    }
    let sew_log = bits(v as u32, 5, 3) as i32;
    let lmul = bits(v as u32, 2, 0) as i32;
    if sew_log > 3 || lmul == 4 {
        return None;
    }
    let lmul_log = if lmul >= 4 { lmul - 8 } else { lmul };
    // (a fractional LMUL needs SEW <= LMUL * ELEN)
    if lmul_log < 0 && sew_log > ELEN_LOG + lmul_log {
        return None;
    }
    Some((sew_log, lmul_log))
}

fn cfg(st: &ArchState) -> Option<Cfg> {
    let (sew_log, lmul_log) = decode_vtype(st.vtype)?;
    Some(Cfg {
        sew_log,
        lmul_log,
        vl: st.vl,
        vstart: st.vstart,
    })
}

/// The registers a group of EMUL `emul_log` takes.
fn regs(emul_log: i32) -> u32 {
    1 << emul_log.max(0)
}

/// A register group starts at a multiple of its size.
fn aligned(reg: u32, emul_log: i32) -> bool {
    emul_log <= 0 || reg & ((1 << emul_log) - 1) == 0
}

fn overlap(a: u32, an: u32, b: u32, bn: u32) -> bool {
    a < b + bn && b < a + an
}

/// The destination group (`dst`, EMUL `de`) may overlap the source group (`src`, EMUL `se`) of another EEW only in
/// the lowest part of the source (a narrower destination), or the highest part of the destination (a wider one, from
/// a source of EMUL at least 1).
fn no_overlap(dst: u32, de: i32, src: u32, se: i32) -> bool {
    let (dn, sn) = (regs(de), regs(se));
    if dn > sn
        && dst < src
        && se >= 0
        && overlap(dst, dn, src, sn)
        && !overlap(dst, dn, src + sn, sn)
    {
        return true;
    }
    !overlap(dst, dn, src, sn)
}

/// Sources of two EEWs may not overlap; a masked instruction's sources (but a mask) may not be v0.
fn sources_ok(vm: bool, a: Option<(u32, i32, i32)>, b: Option<(u32, i32, i32)>) -> bool {
    // (each: register, EEW log2, EMUL log2)
    for s in [a, b].into_iter().flatten() {
        if !vm && s.0 == 0 {
            return false;
        }
    }
    if let (Some(a), Some(b)) = (a, b)
        && a.1 != b.1
        && overlap(a.0, regs(a.2), b.0, regs(b.2))
    {
        return false;
    }
    true
}

/// The element `k` is active: unmasked, or its bit of v0 set.
fn active(r: &Regs, vm: bool, k: u64) -> bool {
    vm || r.bit(0, k)
}

fn sext(v: u64, bits: u32) -> i64 {
    crate::exec::sext(v, bits) as i64
}

fn mask_of(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1 << bits) - 1
    }
}

/// The fixed-point rounding increment of `v` shifted right by `d` (`vxrm`: rnu, rne, rdn, rod).
fn round_inc(v: u128, d: u32, vxrm: u32) -> u128 {
    if d == 0 {
        return 0;
    }
    let bit = |n: u32| (v >> n) & 1;
    let low = |n: u32| {
        if n == 0 {
            0
        } else {
            (v & ((1u128 << n) - 1) != 0) as u128
        }
    };
    match vxrm {
        0 => bit(d - 1),
        1 => bit(d - 1) & (low(d - 1) | bit(d)),
        2 => 0,
        _ => (bit(d) == 0) as u128 & low(d),
    }
}

/// The same for a signed value.
fn round_inc_s(v: i128, d: u32, vxrm: u32) -> i128 {
    round_inc(v as u128, d, vxrm) as i128
}

/// Run the vector instruction `i`.
pub fn exec<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    if st.vs() == sstatus::OFF {
        return Sys::Illegal;
    }
    let r = match i & 0x7f {
        0x57 if bits(i, 14, 12) == 7 => config(st, i),
        0x57 => arith(st, i),
        _ => memory(st, mem, i),
    };
    if r == Sys::Next {
        st.vs_dirty();
    }
    r
}

/// vsetvli, vsetivli, vsetvl.
fn config(st: &mut ArchState, i: u32) -> Sys {
    let (rd, rs1) = (bits(i, 11, 7) as usize, bits(i, 19, 15) as usize);
    let (vtype, avl) = if bits(i, 31, 31) == 0 {
        // vsetvli
        (bits(i, 30, 20) as u64, None)
    } else if bits(i, 31, 30) == 3 {
        // vsetivli: an immediate AVL
        (bits(i, 29, 20) as u64, Some(rs1 as u64))
    } else if bits(i, 31, 25) == 0x40 {
        (st.x[bits(i, 24, 20) as usize], None)
    } else {
        return Sys::Illegal;
    };
    let avl = match avl {
        Some(a) => a,
        None if rs1 != 0 => st.x[rs1],
        None if rd != 0 => u64::MAX,
        // (rd and rs1 x0: vl kept, as long as the new vtype keeps it in range)
        None => st.vl,
    };
    match decode_vtype(vtype) {
        Some((sew_log, lmul_log)) => {
            let max = vlmax(sew_log, lmul_log);
            if bits(i, 31, 31) == 0 && rd == 0 && rs1 == 0 && st.vl > max {
                st.vtype = VILL;
                st.vl = 0;
            } else {
                st.vtype = vtype;
                st.vl = avl.min(max);
            }
        }
        None => {
            st.vtype = VILL;
            st.vl = 0;
        }
    }
    st.vstart = 0;
    if rd != 0 {
        st.x[rd] = st.vl;
    }
    Sys::Next
}

/// The width field's element size (log2 bytes) of a vector load or store.
fn width_eew(w: u32) -> Option<i32> {
    match w {
        0 => Some(0),
        5 => Some(1),
        6 => Some(2),
        7 => Some(3),
        _ => None,
    }
}

/// The vector loads and stores.
fn memory<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    let store = i & 0x7f == 0x27;
    let nf = bits(i, 31, 29) + 1;
    let mew = bits(i, 28, 28);
    let mop = bits(i, 27, 26);
    let vm = bits(i, 25, 25) == 1;
    let (vd, rs1, rs2) = (bits(i, 11, 7), bits(i, 19, 15) as usize, bits(i, 24, 20));
    let Some(eew_log) = width_eew(bits(i, 14, 12)) else {
        return Sys::Illegal;
    };
    if mew != 0 {
        return Sys::Illegal;
    }
    let eew = 1u32 << eew_log;
    let base = st.x[rs1];
    let mut r = Regs::of(st);
    // whole registers and masks do not depend on vtype
    if mop == 0 && rs2 == 0b01000 {
        // vl<nf>re<eew>.v, vs<nf>r.v
        if !matches!(nf, 1 | 2 | 4 | 8) || vd % nf != 0 || (store && eew_log != 0) || !vm {
            return Sys::Illegal;
        }
        let evl = (nf as u64 * VLENB as u64) / eew as u64;
        return elements(st, mem, &mut r, store, st.vstart, evl, |k| {
            Some((base.wrapping_add(k * eew as u64), vd, k, eew))
        });
    }
    if mop == 0 && rs2 == 0b01011 {
        // vlm.v, vsm.v: ceil(vl / 8) bytes
        let Some(c) = cfg(st) else {
            return Sys::Illegal;
        };
        if eew_log != 0 || nf != 1 || !vm {
            return Sys::Illegal;
        }
        let evl = c.vl.div_ceil(8);
        return elements(st, mem, &mut r, store, c.vstart, evl, |k| {
            Some((base.wrapping_add(k), vd, k, 1))
        });
    }
    let Some(c) = cfg(st) else {
        return Sys::Illegal;
    };
    let indexed = mop & 1 == 1;
    // the data's EMUL: EEW / SEW * LMUL, or (indexed) LMUL; the index's EMUL
    let data_log = if indexed { c.sew_log } else { eew_log };
    let emul_log = data_log - c.sew_log + c.lmul_log;
    let iemul_log = eew_log - c.sew_log + c.lmul_log;
    if !(-3..=3).contains(&emul_log) || (indexed && !(-3..=3).contains(&iemul_log)) {
        return Sys::Illegal;
    }
    let fields = nf * regs(emul_log);
    if fields > 8 || vd + fields > 32 || !aligned(vd, emul_log) {
        return Sys::Illegal;
    }
    if !store && !vm && vd == 0 {
        return Sys::Illegal;
    }
    if indexed {
        // (a masked access's index, and an indexed store's data, may not be v0; an indexed store's data and index of
        // two EEWs may not overlap)
        if !aligned(rs2, iemul_log) || (!vm && rs2 == 0) || (store && !vm && vd == 0) {
            return Sys::Illegal;
        }
        if store && eew_log != c.sew_log && overlap(vd, regs(c.lmul_log), rs2, regs(iemul_log)) {
            return Sys::Illegal;
        }
        if !store {
            for f in 0..nf {
                let seg = vd + f * regs(emul_log);
                let ok = if eew_log > c.sew_log {
                    seg == rs2 || no_overlap(seg, emul_log, rs2, iemul_log)
                } else if eew_log < c.sew_log {
                    no_overlap(seg, emul_log, rs2, iemul_log)
                } else {
                    true
                };
                if !ok || (nf > 1 && overlap(seg, regs(emul_log), rs2, regs(iemul_log))) {
                    return Sys::Illegal;
                }
            }
        }
    }
    let size = 1u32 << data_log;
    let fault_first = !store && mop == 0 && rs2 == 0b10000;
    if mop == 0 && !matches!(rs2, 0 | 0b10000) || (store && mop == 0 && rs2 != 0) {
        return Sys::Illegal;
    }
    let stride = st.x[rs2 as usize];
    let group = regs(emul_log);
    let mut k = c.vstart;
    while k < c.vl {
        if active(&r, vm, k) {
            for f in 0..nf {
                let addr = match mop {
                    0 => base.wrapping_add((k * nf as u64 + f as u64) * size as u64),
                    2 => base
                        .wrapping_add(k.wrapping_mul(stride))
                        .wrapping_add(f as u64 * size as u64),
                    _ => base
                        .wrapping_add(r.get(rs2, k, eew))
                        .wrapping_add(f as u64 * size as u64),
                };
                let reg = vd + f * group;
                let res = if store {
                    let v = r.get(reg, k, size);
                    mem.write(st, addr, &v.to_le_bytes()[..size as usize])
                } else {
                    let mut b = [0u8; 8];
                    let res = mem.read(st, addr, &mut b[..size as usize]);
                    if res.is_ok() {
                        r.set(reg, k, size, u64::from_le_bytes(b));
                    }
                    res
                };
                if let Err(fault) = res {
                    if fault_first && k > 0 {
                        // (a fault after the first element: vl ends there, no trap)
                        st.vl = k;
                        r.put(st);
                        st.vstart = 0;
                        return Sys::Next;
                    }
                    r.put(st);
                    st.vstart = k;
                    return Sys::Raise(Exception::from_fault(fault));
                }
            }
        }
        k += 1;
    }
    r.put(st);
    st.vstart = 0;
    Sys::Next
}

/// Elements `from..evl` of a whole-register or mask access, each at the address, register, index and size `at` gives.
fn elements<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    r: &mut Regs,
    store: bool,
    from: u64,
    evl: u64,
    at: impl Fn(u64) -> Option<(u64, u32, u64, u32)>,
) -> Sys {
    for k in from..evl {
        let Some((addr, reg, idx, size)) = at(k) else {
            continue;
        };
        let res = if store {
            let v = r.get(reg, idx, size);
            mem.write(st, addr, &v.to_le_bytes()[..size as usize])
        } else {
            let mut b = [0u8; 8];
            let res = mem.read(st, addr, &mut b[..size as usize]);
            if res.is_ok() {
                r.set(reg, idx, size, u64::from_le_bytes(b));
            }
            res
        };
        if let Err(f) = res {
            r.put(st);
            st.vstart = k;
            return Sys::Raise(Exception::from_fault(f));
        }
    }
    r.put(st);
    st.vstart = 0;
    Sys::Next
}

/// The kinds of the second operand of OP-V.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    V,
    X,
    I,
    F,
}

/// The arithmetic instructions (OP-V but the configuration).
fn arith(st: &mut ArchState, i: u32) -> Sys {
    let f3 = bits(i, 14, 12);
    let f6 = bits(i, 31, 26);
    let vm = bits(i, 25, 25) == 1;
    let (vd, vs1, vs2) = (bits(i, 11, 7), bits(i, 19, 15), bits(i, 24, 20));
    let Some(c) = cfg(st) else {
        // (the whole-register moves, vmv<nr>r.v, also need a valid vtype)
        return Sys::Illegal;
    };
    match f3 {
        0 | 3 | 4 => {
            let src = [Src::V, Src::X, Src::X, Src::I, Src::X][f3 as usize];
            let src = if f3 == 4 { Src::X } else { src };
            opi(st, c, f6, vm, vd, vs1, vs2, src)
        }
        2 | 6 => opm(
            st,
            c,
            f6,
            vm,
            vd,
            vs1,
            vs2,
            if f3 == 2 { Src::V } else { Src::X },
        ),
        1 | 5 => {
            if st.fs() == sstatus::OFF {
                return Sys::Illegal;
            }
            opf(
                st,
                c,
                f6,
                vm,
                vd,
                vs1,
                vs2,
                if f3 == 1 { Src::V } else { Src::F },
            )
        }
        _ => Sys::Illegal,
    }
}

/// The second operand of element `k`: vs1's element, the scalar, or the immediate (sign-extended; `uimm`: not).
fn operand(st: &ArchState, r: &Regs, src: Src, vs1: u32, k: u64, eew: u32, uimm: bool) -> u64 {
    match src {
        Src::V => r.get(vs1, k, eew),
        Src::X => st.x[vs1 as usize],
        Src::I => {
            if uimm {
                vs1 as u64
            } else {
                sext(vs1 as u64, 5) as u64
            }
        }
        Src::F => st.f[vs1 as usize],
    }
}

/// Finish an instruction that wrote the registers: put them back, vstart 0.
fn done(st: &mut ArchState, r: &Regs) -> Sys {
    r.put(st);
    st.vstart = 0;
    Sys::Next
}

/// What a single-width integer instruction computes of an element (`a` vs2's, `b` the second operand, `d` vd's, all
/// of SEW bits; `vxrm`); `None` for an operation that is not single-width. Sets `sat` if it saturated.
#[allow(clippy::too_many_arguments)]
fn single(
    f6: u32,
    opm: bool,
    a: u64,
    b: u64,
    d: u64,
    n: u32,
    vxrm: u32,
    sat: &mut bool,
) -> Option<u64> {
    let m = mask_of(n);
    let (sa, sb) = (sext(a, n), sext(b, n));
    let (ua, ub) = (a & m, b & m);
    let smin = -(1i128 << (n - 1));
    let smax = (1i128 << (n - 1)) - 1;
    let sat_s = |v: i128, sat: &mut bool| -> u64 {
        if v > smax {
            *sat = true;
            smax as u64
        } else if v < smin {
            *sat = true;
            smin as u64
        } else {
            v as u64
        }
    };
    let sh = (b & (n as u64 - 1)) as u32;
    Some(
        (if !opm {
            match f6 {
                0b000000 => a.wrapping_add(b),
                0b000001 => a & !b,
                0b000010 => a.wrapping_sub(b),
                0b000011 => b.wrapping_sub(a),
                0b000100 => ua.min(ub),
                0b000101 => sa.min(sb) as u64,
                0b000110 => ua.max(ub),
                0b000111 => sa.max(sb) as u64,
                0b001001 => a & b,
                0b001010 => a | b,
                0b001011 => a ^ b,
                // vror, vrol (Zvbb)
                0b010100 | 0b010101 => {
                    let s = sh;
                    let (l, rr) = if f6 == 0b010101 {
                        (s, (n - s) % n)
                    } else {
                        ((n - s) % n, s)
                    };
                    ((ua << l) | (ua >> rr)) & m
                }
                0b100000 => {
                    let v = ua as u128 + ub as u128;
                    if v > m as u128 {
                        *sat = true;
                        m
                    } else {
                        v as u64
                    }
                }
                0b100001 => sat_s(sa as i128 + sb as i128, sat),
                0b100010 => {
                    if ua < ub {
                        *sat = true;
                        0
                    } else {
                        ua - ub
                    }
                }
                0b100011 => sat_s(sa as i128 - sb as i128, sat),
                0b100101 => ua << sh,
                // vsmul: (a * b) >> (SEW - 1), rounded, saturated
                0b100111 => {
                    if sa as i128 == smin && sb as i128 == smin {
                        *sat = true;
                        smax as u64
                    } else {
                        let p = sa as i128 * sb as i128;
                        let v = (p >> (n - 1)) + round_inc_s(p, n - 1, vxrm);
                        sat_s(v, sat)
                    }
                }
                0b101000 => ua >> sh,
                0b101001 => (sa >> sh) as u64,
                0b101010 => ((ua as u128 >> sh) + round_inc(ua as u128, sh, vxrm)) as u64,
                0b101011 => ((sa as i128 >> sh) + round_inc_s(sa as i128, sh, vxrm)) as u64,
                _ => return None,
            }
        } else {
            match f6 {
                0b001000 => {
                    let v = ua as u128 + ub as u128;
                    ((v >> 1) + round_inc(v, 1, vxrm)) as u64
                }
                0b001001 => {
                    let v = sa as i128 + sb as i128;
                    ((v >> 1) + round_inc_s(v, 1, vxrm)) as u64
                }
                0b001010 => {
                    let v = (ua as i128 - ub as i128) as u128;
                    ((v as i128 >> 1) + round_inc(v, 1, vxrm) as i128) as u64
                }
                0b001011 => {
                    let v = sa as i128 - sb as i128;
                    ((v >> 1) + round_inc_s(v, 1, vxrm)) as u64
                }
                0b100000 => ua.checked_div(ub).unwrap_or(m),
                0b100001 => {
                    if ub == 0 {
                        m
                    } else if sa as i128 == smin && sb == -1 {
                        a
                    } else {
                        (sa / sb) as u64
                    }
                }
                0b100010 => {
                    if ub == 0 {
                        a
                    } else {
                        ua % ub
                    }
                }
                0b100011 => {
                    if ub == 0 {
                        a
                    } else if sa as i128 == smin && sb == -1 {
                        0
                    } else {
                        (sa % sb) as u64
                    }
                }
                0b100100 => ((ua as u128 * ub as u128) >> n) as u64,
                0b100101 => ua.wrapping_mul(ub),
                0b100110 => ((sa as i128 * ub as i128) >> n) as u64,
                0b100111 => ((sa as i128 * sb as i128) >> n) as u64,
                // vmadd: vd * b + vs2; vnmsub: -(vd * b) + vs2; vmacc: b * vs2 + vd; vnmsac: -(b * vs2) + vd
                0b101001 => d.wrapping_mul(b).wrapping_add(a),
                0b101011 => a.wrapping_sub(d.wrapping_mul(b)),
                0b101101 => b.wrapping_mul(a).wrapping_add(d),
                0b101111 => d.wrapping_sub(b.wrapping_mul(a)),
                _ => return None,
            }
        }) & m,
    )
}

/// OPIVV, OPIVX, OPIVI.
#[allow(clippy::too_many_arguments)]
fn opi(
    st: &mut ArchState,
    c: Cfg,
    f6: u32,
    vm: bool,
    vd: u32,
    vs1: u32,
    vs2: u32,
    src: Src,
) -> Sys {
    let mut r = Regs::of(st);
    let (sew, n, l) = (c.sew(), c.sew_bits(), c.lmul_log);
    let vsrc = (src == Src::V).then_some((vs1, c.sew_log, l));
    let vxrm = (st.vcsr >> 1) & 3;
    let uimm = matches!(f6, 0b001110 | 0b001111 | 0b001100)
        || matches!(
            f6,
            0b100101 | 0b101000..=0b101111 | 0b010100 | 0b010101 | 0b110101
        );
    // the single-width operations
    if matches!(
        f6,
        0b000000..=0b000111 | 0b001001..=0b001011 | 0b100000..=0b100011 | 0b100101 | 0b101000..=0b101011
    ) || (f6 == 0b100111 && src != Src::I)
        || (matches!(f6, 0b010100 | 0b010101) && !(f6 == 0b010101 && src == Src::I))
    {
        // (vsub and vrsub: not both forms of each; vandn: V and X only; vminu..vmax: V and X)
        let ok_form = match f6 {
            0b000001 => src != Src::I,
            0b000010 => src != Src::I,
            0b000011 => src != Src::V,
            0b000100..=0b000111 => src != Src::I,
            0b100010 | 0b100011 => src != Src::I,
            _ => true,
        };
        if !ok_form || !aligned(vd, l) || !aligned(vs2, l) || vsrc.is_some_and(|s| !aligned(s.0, l))
        {
            return Sys::Illegal;
        }
        if !vm && vd == 0 || !sources_ok(vm, Some((vs2, c.sew_log, l)), vsrc) {
            return Sys::Illegal;
        }
        // (vror.vi: its immediate's sixth bit is funct6's lowest)
        let ror_imm = f6 == 0b010101 && src == Src::I;
        let _ = ror_imm;
        let mut sat = false;
        for k in c.vstart..c.vl {
            if !active(&r, vm, k) {
                continue;
            }
            let a = r.get(vs2, k, sew);
            let b = operand(st, &r, src, vs1, k, sew, uimm);
            let v = single(f6, false, a, b, 0, n, vxrm, &mut sat).unwrap();
            r.set(vd, k, sew, v);
        }
        if sat {
            st.vcsr |= 1;
        }
        return done(st, &r);
    }
    match f6 {
        // vror.vi with the immediate's bit 5 set
        0b010101 if src == Src::I => {
            let sh = vs1 | 32;
            if !aligned(vd, l)
                || !aligned(vs2, l)
                || (!vm && vd == 0)
                || !sources_ok(vm, Some((vs2, c.sew_log, l)), None)
            {
                return Sys::Illegal;
            }
            let mut sat = false;
            for k in c.vstart..c.vl {
                if active(&r, vm, k) {
                    let v = single(
                        0b010100,
                        false,
                        r.get(vs2, k, sew),
                        sh as u64,
                        0,
                        n,
                        vxrm,
                        &mut sat,
                    )
                    .unwrap();
                    r.set(vd, k, sew, v);
                }
            }
            done(st, &r)
        }
        // vrgather.vv/vx/vi, vrgatherei16.vv
        0b001100 | 0b001110 if f6 == 0b001100 || src == Src::V => {
            let ei16 = f6 == 0b001110;
            let (ieew, iemul) = if ei16 {
                (2u32, 1 - c.sew_log + l)
            } else {
                (sew, l)
            };
            if ei16 && !(-3..=3).contains(&iemul) {
                return Sys::Illegal;
            }
            if !aligned(vd, l) || !aligned(vs2, l) || (src == Src::V && !aligned(vs1, iemul)) {
                return Sys::Illegal;
            }
            if overlap(vd, regs(l), vs2, regs(l))
                || (src == Src::V && overlap(vd, regs(l), vs1, regs(iemul)))
                || (!vm && vd == 0)
                || !sources_ok(
                    vm,
                    Some((vs2, c.sew_log, l)),
                    (src == Src::V).then_some((vs1, if ei16 { 1 } else { c.sew_log }, iemul)),
                )
            {
                return Sys::Illegal;
            }
            let max = c.vlmax();
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let idx = match src {
                    Src::V => old.get(vs1, k, ieew),
                    Src::X => st.x[vs1 as usize],
                    _ => vs1 as u64,
                };
                let v = if idx < max { old.get(vs2, idx, sew) } else { 0 };
                r.set(vd, k, sew, v);
            }
            done(st, &r)
        }
        // vslideup.vx/vi, vslidedown.vx/vi
        0b001110 | 0b001111 if src != Src::V => {
            let up = f6 == 0b001110;
            if !aligned(vd, l)
                || !aligned(vs2, l)
                || (!vm && vd == 0)
                || !sources_ok(vm, Some((vs2, c.sew_log, l)), None)
            {
                return Sys::Illegal;
            }
            if up && vd == vs2 {
                return Sys::Illegal;
            }
            let off = if src == Src::X {
                st.x[vs1 as usize]
            } else {
                vs1 as u64
            };
            let max = c.vlmax();
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                if up {
                    if k >= off {
                        r.set(vd, k, sew, old.get(vs2, k - off, sew));
                    }
                } else {
                    let j = k.checked_add(off);
                    let v = match j {
                        Some(j) if j < max => old.get(vs2, j, sew),
                        _ => 0,
                    };
                    r.set(vd, k, sew, v);
                }
            }
            done(st, &r)
        }
        // vadc, vsbc (vm must be 0: the carry), vmadc, vmsbc (mask results)
        0b010000 | 0b010010 => {
            if vm || vd == 0 || (f6 == 0b010010 && src == Src::I) {
                return Sys::Illegal;
            }
            // (a source may be v0, the carry's register, as QEMU 11.1 has it)
            if !aligned(vd, l) || !aligned(vs2, l) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            let m = mask_of(n);
            for k in c.vstart..c.vl {
                let a = r.get(vs2, k, sew);
                let b = operand(st, &r, src, vs1, k, sew, false) & m;
                let cy = r.bit(0, k) as u64;
                let v = if f6 == 0b010000 {
                    a.wrapping_add(b).wrapping_add(cy)
                } else {
                    a.wrapping_sub(b).wrapping_sub(cy)
                };
                r.set(vd, k, sew, v & m);
            }
            done(st, &r)
        }
        0b010001 | 0b010011 => {
            if f6 == 0b010011 && src == Src::I {
                return Sys::Illegal;
            }
            if !aligned(vs2, l) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            if (vd != vs2 && !no_overlap(vd, 0, vs2, l))
                || vsrc.is_some_and(|s| vd != s.0 && !no_overlap(vd, 0, s.0, l))
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            let m = mask_of(n);
            for k in c.vstart..c.vl {
                let a = old.get(vs2, k, sew) as u128;
                let b = (operand(st, &old, src, vs1, k, sew, false) & m) as u128;
                let cy = if vm { 0 } else { old.bit(0, k) as u128 };
                let out = if f6 == 0b010001 {
                    a + b + cy > m as u128
                } else {
                    a < b + cy
                };
                r.set_bit(vd, k, out);
            }
            done(st, &r)
        }
        // vmerge, vmv.v.*
        0b010111 => {
            if !aligned(vd, l) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            if vm {
                if vs2 != 0 {
                    return Sys::Illegal;
                }
            } else if vd == 0
                || !aligned(vs2, l)
                || !sources_ok(false, Some((vs2, c.sew_log, l)), vsrc)
            {
                return Sys::Illegal;
            }
            let m = mask_of(n);
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                let v = if vm || old.bit(0, k) {
                    operand(st, &old, src, vs1, k, sew, false) & m
                } else {
                    old.get(vs2, k, sew)
                };
                r.set(vd, k, sew, v);
            }
            done(st, &r)
        }
        // the integer comparisons
        0b011000..=0b011111 => {
            let ok = match f6 {
                0b011010 | 0b011011 => src != Src::I,
                0b011110 | 0b011111 => src != Src::V,
                _ => true,
            };
            if !ok || !aligned(vs2, l) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            // (a mask result: its sources may be v0 though masked, as QEMU has it)
            if (vd != vs2 && !no_overlap(vd, 0, vs2, l))
                || vsrc.is_some_and(|s| vd != s.0 && !no_overlap(vd, 0, s.0, l))
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            let m = mask_of(n);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let a = old.get(vs2, k, sew);
                let b = operand(st, &old, src, vs1, k, sew, false) & m;
                let (sa, sb) = (sext(a, n), sext(b, n));
                let out = match f6 {
                    0b011000 => a == b,
                    0b011001 => a != b,
                    0b011010 => a < b,
                    0b011011 => sa < sb,
                    0b011100 => a <= b,
                    0b011101 => sa <= sb,
                    0b011110 => a > b,
                    _ => sa > sb,
                };
                r.set_bit(vd, k, out);
            }
            done(st, &r)
        }
        // vmv<nr>r.v
        0b100111 if src == Src::I => {
            let nr = vs1 + 1;
            if !matches!(nr, 1 | 2 | 4 | 8)
                || !vd.is_multiple_of(nr)
                || !vs2.is_multiple_of(nr)
                || !vm
            {
                return Sys::Illegal;
            }
            let evl = nr as u64 * VLENB as u64 / sew as u64;
            let old = Regs::of(st);
            for k in c.vstart..evl {
                r.set(vd, k, sew, old.get(vs2, k, sew));
            }
            done(st, &r)
        }
        // vnsrl, vnsra, vnclipu, vnclip (vs2 of 2 * SEW)
        0b101100..=0b101111 => {
            if c.sew_log >= 3
                || l > 2
                || !aligned(vs2, l + 1)
                || !aligned(vd, l)
                || (!vm && vd == 0)
            {
                return Sys::Illegal;
            }
            if (vd != vs2 && !no_overlap(vd, l, vs2, l + 1))
                || vsrc.is_some_and(|s| !aligned(s.0, l))
                || !sources_ok(vm, Some((vs2, c.sew_log + 1, l + 1)), vsrc)
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            let mut sat = false;
            let w = 2 * n;
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let a = old.get(vs2, k, 2 * sew);
                let sh = (operand(st, &old, src, vs1, k, sew, true) & (w as u64 - 1)) as u32;
                let v = match f6 {
                    0b101100 => a >> sh,
                    0b101101 => (sext(a, w) >> sh) as u64,
                    0b101110 => {
                        let v = (a as u128 >> sh) + round_inc(a as u128, sh, vxrm);
                        if v > mask_of(n) as u128 {
                            sat = true;
                            mask_of(n)
                        } else {
                            v as u64
                        }
                    }
                    _ => {
                        let s = sext(a, w) as i128;
                        let v = (s >> sh) + round_inc_s(s, sh, vxrm);
                        let (lo, hi) = (-(1i128 << (n - 1)), (1i128 << (n - 1)) - 1);
                        if v > hi {
                            sat = true;
                            hi as u64
                        } else if v < lo {
                            sat = true;
                            lo as u64
                        } else {
                            v as u64
                        }
                    }
                };
                r.set(vd, k, sew, v & mask_of(n));
            }
            if sat {
                st.vcsr |= 1;
            }
            done(st, &r)
        }
        // vwredsumu, vwredsum
        0b110000 | 0b110001 if src == Src::V => {
            // (vd and vs1 are one register of 2 * SEW whatever LMUL is)
            if c.sew_log >= 3
                || !aligned(vs2, l)
                || c.vstart != 0
                || (!vm && (vs1 == 0 || vs2 == 0))
                || overlap(vs1, 1, vs2, regs(l))
            {
                return Sys::Illegal;
            }
            if c.vl == 0 {
                return done(st, &r);
            }
            let signed = f6 == 0b110001;
            let mut acc = r.get(vs1, 0, 2 * sew);
            for k in 0..c.vl {
                if active(&r, vm, k) {
                    let a = r.get(vs2, k, sew);
                    let a = if signed { sext(a, n) as u64 } else { a };
                    acc = acc.wrapping_add(a);
                }
            }
            r.set(vd, 0, 2 * sew, acc & mask_of(2 * n));
            done(st, &r)
        }
        // vwsll (Zvbb)
        0b110101 => {
            if c.sew_log >= 3
                || l > 2
                || !aligned(vd, l + 1)
                || !aligned(vs2, l)
                || (!vm && vd == 0)
            {
                return Sys::Illegal;
            }
            if !no_overlap(vd, l + 1, vs2, l)
                || vsrc.is_some_and(|s| !aligned(s.0, l) || !no_overlap(vd, l + 1, s.0, l))
                || !sources_ok(vm, Some((vs2, c.sew_log, l)), vsrc)
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                if active(&old, vm, k) {
                    let a = old.get(vs2, k, sew);
                    let sh = operand(st, &old, src, vs1, k, sew, true) & (2 * n as u64 - 1);
                    r.set(vd, k, 2 * sew, (a << sh) & mask_of(2 * n));
                }
            }
            done(st, &r)
        }
        _ => Sys::Illegal,
    }
}

/// OPMVV, OPMVX.
#[allow(clippy::too_many_arguments)]
fn opm(
    st: &mut ArchState,
    c: Cfg,
    f6: u32,
    vm: bool,
    vd: u32,
    vs1: u32,
    vs2: u32,
    src: Src,
) -> Sys {
    let mut r = Regs::of(st);
    let (sew, n, l) = (c.sew(), c.sew_bits(), c.lmul_log);
    let vsrc = (src == Src::V).then_some((vs1, c.sew_log, l));
    let vxrm = (st.vcsr >> 1) & 3;
    let m = mask_of(n);
    match f6 {
        // the reductions
        0b000000..=0b000111 if src == Src::V => {
            // (masked: neither source may be v0)
            if !aligned(vs2, l) || c.vstart != 0 || (!vm && (vs1 == 0 || vs2 == 0)) {
                return Sys::Illegal;
            }
            if c.vl == 0 {
                return done(st, &r);
            }
            let mut acc = r.get(vs1, 0, sew);
            for k in 0..c.vl {
                if !active(&r, vm, k) {
                    continue;
                }
                let a = r.get(vs2, k, sew);
                let (sa, sacc) = (sext(a, n), sext(acc, n));
                acc = match f6 {
                    0 => acc.wrapping_add(a),
                    1 => acc & a,
                    2 => acc | a,
                    3 => acc ^ a,
                    4 => acc.min(a),
                    5 => sacc.min(sa) as u64,
                    6 => acc.max(a),
                    _ => sacc.max(sa) as u64,
                } & m;
            }
            r.set(vd, 0, sew, acc);
            done(st, &r)
        }
        // vaaddu, vaadd, vasubu, vasub; vdivu..vmulh; the multiply-adds
        0b001000..=0b001011 | 0b100000..=0b100111 | 0b101001 | 0b101011 | 0b101101 | 0b101111 => {
            if !aligned(vd, l)
                || !aligned(vs2, l)
                || vsrc.is_some_and(|s| !aligned(s.0, l))
                || (!vm && vd == 0)
            {
                return Sys::Illegal;
            }
            if !sources_ok(vm, Some((vs2, c.sew_log, l)), vsrc) {
                return Sys::Illegal;
            }
            let mut sat = false;
            for k in c.vstart..c.vl {
                if !active(&r, vm, k) {
                    continue;
                }
                let a = r.get(vs2, k, sew);
                let b = operand(st, &r, src, vs1, k, sew, false) & m;
                let d = r.get(vd, k, sew);
                let v = single(f6, true, a, b, d, n, vxrm, &mut sat).unwrap();
                r.set(vd, k, sew, v);
            }
            done(st, &r)
        }
        // vslide1up, vslide1down
        0b001110 | 0b001111 if src == Src::X => slide1(
            st,
            c,
            r,
            f6 == 0b001110,
            vm,
            vd,
            vs2,
            st.x[vs1 as usize] & m,
        ),
        // vmv.x.s, vcpop.m, vfirst.m
        0b010000 if src == Src::V => match vs1 {
            0 if !vm => Sys::Illegal,
            0 => {
                let v = sext(r.get(vs2, 0, sew), n) as u64;
                if vd != 0 {
                    st.x[vd as usize] = v;
                }
                st.vstart = 0;
                Sys::Next
            }
            0b10000 | 0b10001 => {
                if c.vstart != 0 {
                    return Sys::Illegal;
                }
                let mut count = 0u64;
                let mut first = u64::MAX;
                for k in 0..c.vl {
                    if active(&r, vm, k) && r.bit(vs2, k) {
                        count += 1;
                        if first == u64::MAX {
                            first = k;
                        }
                    }
                }
                if vd != 0 {
                    st.x[vd as usize] = if vs1 == 0b10000 { count } else { first };
                }
                st.vstart = 0;
                Sys::Next
            }
            _ => Sys::Illegal,
        },
        // vmv.s.x
        0b010000 if src == Src::X => {
            if vs2 != 0 || !vm {
                return Sys::Illegal;
            }
            if c.vstart < c.vl {
                r.set(vd, 0, sew, st.x[vs1 as usize] & m);
            }
            done(st, &r)
        }
        // vzext, vsext; vbrev8, vrev8, vbrev, vclz, vctz, vcpop.v (Zvbb)
        0b010010 if src == Src::V => {
            let ext = match vs1 {
                0b00010..=0b00111 => Some(((4 - (vs1 >> 1)) as i32, vs1 & 1 == 1)),
                _ => None,
            };
            if let Some((shift, signed)) = ext {
                // (vf8: 3, vf4: 2, vf2: 1)
                let f = shift;
                let seew = c.sew_log - f;
                let semul = l - f;
                if seew < 0
                    || semul < -3
                    || !aligned(vd, l)
                    || !aligned(vs2, semul)
                    || (!vm && vd == 0)
                {
                    return Sys::Illegal;
                }
                if !no_overlap(vd, l, vs2, semul) || !sources_ok(vm, Some((vs2, seew, semul)), None)
                {
                    return Sys::Illegal;
                }
                let old = Regs::of(st);
                let sb = 8u32 << seew;
                for k in c.vstart..c.vl {
                    if active(&old, vm, k) {
                        let a = old.get(vs2, k, 1 << seew);
                        let v = if signed { sext(a, sb) as u64 } else { a };
                        r.set(vd, k, sew, v & m);
                    }
                }
                return done(st, &r);
            }
            if !matches!(
                vs1,
                0b01000 | 0b01001 | 0b01010 | 0b01100 | 0b01101 | 0b01110
            ) {
                return Sys::Illegal;
            }
            if !aligned(vd, l)
                || !aligned(vs2, l)
                || (!vm && vd == 0)
                || !sources_ok(vm, Some((vs2, c.sew_log, l)), None)
            {
                return Sys::Illegal;
            }
            for k in c.vstart..c.vl {
                if !active(&r, vm, k) {
                    continue;
                }
                let a = r.get(vs2, k, sew);
                let v = match vs1 {
                    0b01000 => {
                        let mut v = 0u64;
                        for b in 0..sew {
                            v |= ((((a >> (8 * b)) as u8).reverse_bits()) as u64) << (8 * b);
                        }
                        v
                    }
                    0b01001 => a.swap_bytes() >> (64 - n),
                    0b01010 => a.reverse_bits() >> (64 - n),
                    0b01100 => (a.leading_zeros() - (64 - n)) as u64,
                    0b01101 => a.trailing_zeros().min(n) as u64,
                    _ => a.count_ones() as u64,
                };
                r.set(vd, k, sew, v & m);
            }
            done(st, &r)
        }
        // vmsbf, vmsof, vmsif, viota, vid
        0b010100 if src == Src::V => {
            if c.vstart != 0 && vs1 != 0b10001 {
                return Sys::Illegal;
            }
            match vs1 {
                0b00001..=0b00011 => {
                    if vd == vs2 || (!vm && vd == 0) {
                        return Sys::Illegal;
                    }
                    let old = Regs::of(st);
                    let mut seen = false;
                    for k in 0..c.vl {
                        if !active(&old, vm, k) {
                            continue;
                        }
                        let b = old.bit(vs2, k);
                        let out = match vs1 {
                            0b00001 => !seen && !b,
                            0b00010 => !seen && b,
                            _ => !seen,
                        };
                        seen |= b;
                        r.set_bit(vd, k, out);
                    }
                    done(st, &r)
                }
                0b10000 => {
                    if !aligned(vd, l) || overlap(vd, regs(l), vs2, 1) || (!vm && vd == 0) {
                        return Sys::Illegal;
                    }
                    let old = Regs::of(st);
                    let mut count = 0u64;
                    for k in 0..c.vl {
                        if !active(&old, vm, k) {
                            continue;
                        }
                        r.set(vd, k, sew, count & m);
                        count += old.bit(vs2, k) as u64;
                    }
                    done(st, &r)
                }
                0b10001 => {
                    if vs2 != 0 || !aligned(vd, l) || (!vm && vd == 0) {
                        return Sys::Illegal;
                    }
                    for k in c.vstart..c.vl {
                        if active(&r, vm, k) {
                            r.set(vd, k, sew, k & m);
                        }
                    }
                    done(st, &r)
                }
                _ => Sys::Illegal,
            }
        }
        // vcompress
        0b010111 if src == Src::V => {
            if !vm || c.vstart != 0 || !aligned(vd, l) || !aligned(vs2, l) {
                return Sys::Illegal;
            }
            if overlap(vd, regs(l), vs2, regs(l)) || overlap(vd, regs(l), vs1, 1) {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            let mut j = 0;
            for k in 0..c.vl {
                if old.bit(vs1, k) {
                    r.set(vd, j, sew, old.get(vs2, k, sew));
                    j += 1;
                }
            }
            done(st, &r)
        }
        // the mask logical instructions
        0b011000..=0b011111 if src == Src::V => {
            if !vm {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                let (a, b) = (old.bit(vs2, k), old.bit(vs1, k));
                let v = match f6 {
                    0b011000 => a && !b,
                    0b011001 => a && b,
                    0b011010 => a || b,
                    0b011011 => a ^ b,
                    0b011100 => a || !b,
                    0b011101 => !(a && b),
                    0b011110 => !(a || b),
                    _ => !(a ^ b),
                };
                r.set_bit(vd, k, v);
            }
            done(st, &r)
        }
        // the widening instructions: vwaddu .. vwsub (2 * SEW = SEW op SEW), the .w forms (2 * SEW op SEW), the
        // multiplies and multiply-adds
        0b110000..=0b111111 => {
            if f6 == 0b111001 || (f6 == 0b111110 && src == Src::V) {
                return Sys::Illegal;
            }
            if c.sew_log >= 3 || l > 2 || !aligned(vd, l + 1) || (!vm && vd == 0) {
                return Sys::Illegal;
            }
            let wide_a = matches!(f6, 0b110100..=0b110111);
            let ae = if wide_a {
                (c.sew_log + 1, l + 1)
            } else {
                (c.sew_log, l)
            };
            if !aligned(vs2, ae.1) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            // (a multiply-add reads vd too, of another EEW than its sources: no overlap at all)
            let acc = f6 >= 0b111100;
            if (!wide_a && !no_overlap(vd, l + 1, vs2, l))
                || vsrc.is_some_and(|s| !no_overlap(vd, l + 1, s.0, l))
                || !sources_ok(vm, Some((vs2, ae.0, ae.1)), vsrc)
                || (acc && overlap(vd, regs(l + 1), vs2, regs(l)))
                || (acc && vsrc.is_some_and(|s| overlap(vd, regs(l + 1), s.0, regs(l))))
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            let w = 2 * n;
            let wm = mask_of(w);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let a = old.get(vs2, k, if wide_a { 2 * sew } else { sew });
                let b = operand(st, &old, src, vs1, k, sew, false) & m;
                let d = old.get(vd, k, 2 * sew);
                let (za, zb) = (a as i128, b as i128);
                let (sa, sb) = (
                    sext(a, if wide_a { w } else { n }) as i128,
                    sext(b, n) as i128,
                );
                let v: i128 = match f6 {
                    0b110000 => za + zb,
                    0b110001 => sa + sb,
                    0b110010 => za - zb,
                    0b110011 => sa - sb,
                    0b110100 => za + zb,
                    0b110101 => sa + sb,
                    0b110110 => za - zb,
                    0b110111 => sa - sb,
                    0b111000 => za * zb,
                    0b111010 => sa * zb,
                    0b111011 => sa * sb,
                    0b111100 => d as i128 + zb * za,
                    0b111101 => d as i128 + sb * sa,
                    // vwmaccus: unsigned scalar times signed vector; vwmaccsu: signed scalar times unsigned vector
                    0b111110 => d as i128 + zb * sa,
                    _ => d as i128 + sb * za,
                };
                r.set(vd, k, 2 * sew, v as u64 & wm);
            }
            done(st, &r)
        }
        _ => Sys::Illegal,
    }
}

/// vslide1up, vslide1down (and the floating-point forms): the scalar `x` into the first or last element.
#[allow(clippy::too_many_arguments)]
fn slide1(
    st: &mut ArchState,
    c: Cfg,
    mut r: Regs,
    up: bool,
    vm: bool,
    vd: u32,
    vs2: u32,
    x: u64,
) -> Sys {
    let (sew, l) = (c.sew(), c.lmul_log);
    if !aligned(vd, l)
        || !aligned(vs2, l)
        || (!vm && vd == 0)
        || !sources_ok(vm, Some((vs2, c.sew_log, l)), None)
    {
        return Sys::Illegal;
    }
    if up && overlap(vd, regs(l), vs2, regs(l)) {
        return Sys::Illegal;
    }
    let old = Regs::of(st);
    for k in c.vstart..c.vl {
        if !active(&old, vm, k) {
            continue;
        }
        let v = if up {
            if k == 0 { x } else { old.get(vs2, k - 1, sew) }
        } else if k + 1 == c.vl {
            x
        } else {
            old.get(vs2, k + 1, sew)
        };
        r.set(vd, k, sew, v);
    }
    done(st, &r)
}

/// The floating-point format of `sew_log`; half precision only for the conversions of Zvfhmin.
fn prec(sew_log: i32) -> Option<Prec> {
    match sew_log {
        2 => Some(Prec::S),
        3 => Some(Prec::D),
        _ => None,
    }
}

fn wider(p: Prec) -> Prec {
    match p {
        Prec::H => Prec::S,
        _ => Prec::D,
    }
}

/// OPFVV, OPFVF.
#[allow(clippy::too_many_arguments)]
fn opf(
    st: &mut ArchState,
    c: Cfg,
    f6: u32,
    vm: bool,
    vd: u32,
    vs1: u32,
    vs2: u32,
    src: Src,
) -> Sys {
    let Some(rm) = fpu::round_of(st.frm()) else {
        return Sys::Illegal;
    };
    let mut r = Regs::of(st);
    let (sew, l) = (c.sew(), c.lmul_log);
    let vsrc = (src == Src::V).then_some((vs1, c.sew_log, l));
    let mut fp = Fpu::new(rm);
    if f6 == 0b010010 && src == Src::V {
        return convert(st, c, &mut r, &mut fp, vm, vd, vs1, vs2);
    }
    let Some(p) = prec(c.sew_log) else {
        return Sys::Illegal;
    };
    let scalar = |st: &ArchState, p: Prec| p.unbox(st.f[vs1 as usize]);
    let accrue = |st: &mut ArchState, fp: &Fpu| {
        if fp.flags != 0 {
            st.fcsr |= fp.flags;
            st.fs_dirty();
        }
    };
    let single_ok = |st: &ArchState| {
        aligned(vd, l)
            && aligned(vs2, l)
            && vsrc.is_none_or(|s| aligned(s.0, l))
            && (vm || vd != 0)
            && sources_ok(vm, Some((vs2, c.sew_log, l)), vsrc)
            && st.fs() != sstatus::OFF
    };
    match f6 {
        // the single-width arithmetic: vfadd, vfsub, vfmin, vfmax, vfsgnj*, vfdiv, vfrdiv, vfmul, vfrsub, the fused
        // multiply-adds
        0b000000
        | 0b000010
        | 0b000100
        | 0b000110
        | 0b001000..=0b001010
        | 0b100000
        | 0b100001
        | 0b100100
        | 0b100111
        | 0b101000..=0b101111 => {
            if matches!(f6, 0b100001 | 0b100111) && src == Src::V {
                return Sys::Illegal;
            }
            if !single_ok(st) {
                return Sys::Illegal;
            }
            for k in c.vstart..c.vl {
                if !active(&r, vm, k) {
                    continue;
                }
                let a = r.get(vs2, k, sew);
                let b = if src == Src::F {
                    scalar(st, p)
                } else {
                    r.get(vs1, k, sew)
                };
                let d = r.get(vd, k, sew);
                let s = p.sign();
                let v = match f6 {
                    0b000000 => fp.op(Op::Add, p, a, b),
                    0b000010 => fp.op(Op::Sub, p, a, b),
                    0b000100 => fp.min_max(p, a, b, false, false),
                    0b000110 => fp.min_max(p, a, b, true, false),
                    0b001000 => (a & !s) | (b & s),
                    0b001001 => (a & !s) | (!b & s),
                    0b001010 => a ^ (b & s),
                    0b100000 => fp.op(Op::Div, p, a, b),
                    0b100001 => fp.op(Op::Div, p, b, a),
                    0b100100 => fp.op(Op::Mul, p, a, b),
                    0b100111 => fp.op(Op::Sub, p, b, a),
                    // vfmadd: (vd * b) + vs2; vfnmadd: -(vd * b) - vs2; vfmsub: (vd * b) - vs2; vfnmsub: -(vd * b) + vs2
                    0b101000 => fp.mul_add(p, d, b, a, false, false),
                    0b101001 => fp.mul_add(p, d, b, a, true, true),
                    0b101010 => fp.mul_add(p, d, b, a, false, true),
                    0b101011 => fp.mul_add(p, d, b, a, true, false),
                    // vfmacc: (b * vs2) + vd; vfnmacc: -(b * vs2) - vd; vfmsac: (b * vs2) - vd; vfnmsac: -(b * vs2) + vd
                    0b101100 => fp.mul_add(p, b, a, d, false, false),
                    0b101101 => fp.mul_add(p, b, a, d, true, true),
                    0b101110 => fp.mul_add(p, b, a, d, false, true),
                    _ => fp.mul_add(p, b, a, d, true, false),
                };
                r.set(vd, k, sew, v & p.mask());
            }
            accrue(st, &fp);
            done(st, &r)
        }
        // the reductions: vfredusum, vfredosum (in order), vfredmin, vfredmax
        0b000001 | 0b000011 | 0b000101 | 0b000111 if src == Src::V => {
            if !aligned(vs2, l) || c.vstart != 0 || (!vm && (vs1 == 0 || vs2 == 0)) {
                return Sys::Illegal;
            }
            if c.vl == 0 {
                return done(st, &r);
            }
            let mut acc = r.get(vs1, 0, sew);
            for k in 0..c.vl {
                if active(&r, vm, k) {
                    let a = r.get(vs2, k, sew);
                    acc = match f6 {
                        0b000101 => fp.min_max(p, acc, a, false, false),
                        0b000111 => fp.min_max(p, acc, a, true, false),
                        _ => fp.op(Op::Add, p, acc, a),
                    };
                }
            }
            r.set(vd, 0, sew, acc);
            accrue(st, &fp);
            done(st, &r)
        }
        // vfslide1up, vfslide1down
        0b001110 | 0b001111 if src == Src::F => {
            let x = scalar(st, p);
            slide1(st, c, r, f6 == 0b001110, vm, vd, vs2, x)
        }
        // vfmv.f.s
        0b010000 if src == Src::V => {
            if vs1 != 0 || !vm {
                return Sys::Illegal;
            }
            st.f[vd as usize] = p.boxed(r.get(vs2, 0, sew));
            st.fs_dirty();
            st.vstart = 0;
            Sys::Next
        }
        // vfmv.s.f
        0b010000 if src == Src::F => {
            if vs2 != 0 || !vm {
                return Sys::Illegal;
            }
            if c.vstart < c.vl {
                r.set(vd, 0, sew, scalar(st, p));
            }
            done(st, &r)
        }
        // the conversions (their formats are their own: `convert`)
        0b010010 if src == Src::V => unreachable!("taken before"),
        // vfsqrt, vfrsqrt7, vfrec7, vfclass
        0b010011 if src == Src::V => {
            if !matches!(vs1, 0 | 0b00100 | 0b00101 | 0b10000)
                || !aligned(vd, l)
                || !aligned(vs2, l)
                || (!vm && vd == 0)
            {
                return Sys::Illegal;
            }
            if !sources_ok(vm, Some((vs2, c.sew_log, l)), None) {
                return Sys::Illegal;
            }
            for k in c.vstart..c.vl {
                if !active(&r, vm, k) {
                    continue;
                }
                let a = r.get(vs2, k, sew);
                let v = match vs1 {
                    0 => fp.sqrt(p, a),
                    0b00100 => rsqrt7(&mut fp, p, a),
                    0b00101 => rec7(&mut fp, p, a, st.frm()),
                    _ => fpu::classify(p, a),
                };
                r.set(vd, k, sew, v);
            }
            accrue(st, &fp);
            done(st, &r)
        }
        // vfmerge, vfmv.v.f
        0b010111 if src == Src::F => {
            if !aligned(vd, l) {
                return Sys::Illegal;
            }
            if vm {
                if vs2 != 0 {
                    return Sys::Illegal;
                }
            } else if vd == 0
                || !aligned(vs2, l)
                || !sources_ok(false, Some((vs2, c.sew_log, l)), None)
            {
                return Sys::Illegal;
            }
            let x = scalar(st, p);
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                let v = if vm || old.bit(0, k) {
                    x
                } else {
                    old.get(vs2, k, sew)
                };
                r.set(vd, k, sew, v);
            }
            done(st, &r)
        }
        // the comparisons
        0b011000 | 0b011001 | 0b011011 | 0b011100 | 0b011101 | 0b011111 => {
            if matches!(f6, 0b011101 | 0b011111) && src == Src::V {
                return Sys::Illegal;
            }
            if !aligned(vs2, l) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            if (vd != vs2 && !no_overlap(vd, 0, vs2, l))
                || vsrc.is_some_and(|s| vd != s.0 && !no_overlap(vd, 0, s.0, l))
            {
                return Sys::Illegal;
            }
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let a = old.get(vs2, k, sew);
                let b = if src == Src::F {
                    scalar(st, p)
                } else {
                    old.get(vs1, k, sew)
                };
                let out = match f6 {
                    0b011000 => fp.compare(p, a, b, Cmp::Eq, true),
                    0b011001 => fp.compare(p, a, b, Cmp::Le, false),
                    0b011011 => fp.compare(p, a, b, Cmp::Lt, false),
                    0b011100 => !fp.compare(p, a, b, Cmp::Eq, true),
                    0b011101 => fp.compare(p, b, a, Cmp::Lt, false),
                    _ => fp.compare(p, b, a, Cmp::Le, false),
                };
                r.set_bit(vd, k, out);
            }
            accrue(st, &fp);
            done(st, &r)
        }
        // the widening arithmetic: vfwadd, vfwsub (.vv, .vf, .wv, .wf), vfwmul, vfwmacc ...
        0b110000 | 0b110010 | 0b110100 | 0b110110 | 0b111000 | 0b111100..=0b111111 => {
            if c.sew_log != 2 || l > 2 || !aligned(vd, l + 1) || (!vm && vd == 0) {
                return Sys::Illegal;
            }
            let wide_a = matches!(f6, 0b110100 | 0b110110);
            let ae = if wide_a {
                (c.sew_log + 1, l + 1)
            } else {
                (c.sew_log, l)
            };
            if !aligned(vs2, ae.1) || vsrc.is_some_and(|s| !aligned(s.0, l)) {
                return Sys::Illegal;
            }
            let acc = f6 >= 0b111100;
            if (!wide_a && !no_overlap(vd, l + 1, vs2, l))
                || vsrc.is_some_and(|s| !no_overlap(vd, l + 1, s.0, l))
                || !sources_ok(vm, Some((vs2, ae.0, ae.1)), vsrc)
                || (acc && overlap(vd, regs(l + 1), vs2, regs(l)))
                || (acc && vsrc.is_some_and(|s| overlap(vd, regs(l + 1), s.0, regs(l))))
            {
                return Sys::Illegal;
            }
            let wp = wider(p);
            let old = Regs::of(st);
            for k in c.vstart..c.vl {
                if !active(&old, vm, k) {
                    continue;
                }
                let a = if wide_a {
                    old.get(vs2, k, 2 * sew)
                } else {
                    fp.convert(p, wp, old.get(vs2, k, sew))
                };
                let b0 = if src == Src::F {
                    scalar(st, p)
                } else {
                    old.get(vs1, k, sew)
                };
                let b = fp.convert(p, wp, b0);
                let d = old.get(vd, k, 2 * sew);
                let v = match f6 {
                    0b110000 | 0b110100 => fp.op(Op::Add, wp, a, b),
                    0b110010 | 0b110110 => fp.op(Op::Sub, wp, a, b),
                    0b111000 => fp.op(Op::Mul, wp, a, b),
                    0b111100 => fp.mul_add(wp, b, a, d, false, false),
                    0b111101 => fp.mul_add(wp, b, a, d, true, true),
                    0b111110 => fp.mul_add(wp, b, a, d, false, true),
                    _ => fp.mul_add(wp, b, a, d, true, false),
                };
                r.set(vd, k, 2 * sew, v);
            }
            accrue(st, &fp);
            done(st, &r)
        }
        // vfwredusum, vfwredosum
        0b110001 | 0b110011 if src == Src::V => {
            if c.sew_log != 2
                || !aligned(vs2, l)
                || c.vstart != 0
                || (!vm && (vs1 == 0 || vs2 == 0))
                || overlap(vs1, 1, vs2, regs(l))
            {
                return Sys::Illegal;
            }
            if c.vl == 0 {
                return done(st, &r);
            }
            let wp = wider(p);
            let mut acc = r.get(vs1, 0, 2 * sew);
            for k in 0..c.vl {
                if active(&r, vm, k) {
                    let a = fp.convert(p, wp, r.get(vs2, k, sew));
                    acc = fp.op(Op::Add, wp, acc, a);
                }
            }
            r.set(vd, 0, 2 * sew, acc);
            accrue(st, &fp);
            done(st, &r)
        }
        _ => Sys::Illegal,
    }
}

/// The conversions (VFUNARY0): single-width, widening, narrowing. Each takes the formats it names: a floating-point
/// one must be single or double precision, but half precision for vfwcvt.f.f.v and vfncvt.f.f.w (Zvfhmin).
#[allow(clippy::too_many_arguments)]
fn convert(
    st: &mut ArchState,
    c: Cfg,
    r: &mut Regs,
    fp: &mut Fpu,
    vm: bool,
    vd: u32,
    vs1: u32,
    vs2: u32,
) -> Sys {
    let (sew, l) = (c.sew(), c.lmul_log);
    let n = c.sew_bits();
    let (kind, op) = (vs1 >> 3, vs1 & 7);
    if kind > 2 || (kind == 0 && matches!(op, 4 | 5)) || (kind == 1 && op == 5) {
        return Sys::Illegal;
    }
    // the floating-point format: of the source (to an integer, f.f) or of the destination (from an integer)
    let float = match (kind, op) {
        (0, _) => prec(c.sew_log),
        (1, 2 | 3) => prec(c.sew_log + 1),
        (1, 4) if c.sew_log == 1 => Some(Prec::H),
        (1, _) => prec(c.sew_log).filter(|_| c.sew_log < 3),
        (2, 2 | 3) => prec(c.sew_log).filter(|_| c.sew_log < 3),
        (2, 4) if c.sew_log == 1 => Some(Prec::H),
        (2, 5) => prec(c.sew_log).filter(|_| c.sew_log < 3),
        (2, 4) => prec(c.sew_log).filter(|_| c.sew_log < 3),
        _ => prec(c.sew_log + 1).filter(|_| c.sew_log < 3),
    };
    let Some(p) = float else {
        return Sys::Illegal;
    };
    let saved = fp.rm;
    if matches!(op, 6 | 7) {
        fp.rm = Round::TowardZero;
    }
    let ok = match kind {
        0 => aligned(vd, l) && aligned(vs2, l) && sources_ok(vm, Some((vs2, c.sew_log, l)), None),
        1 => {
            l <= 2
                && aligned(vd, l + 1)
                && aligned(vs2, l)
                && no_overlap(vd, l + 1, vs2, l)
                && sources_ok(vm, Some((vs2, c.sew_log, l)), None)
        }
        _ => {
            l <= 2
                && aligned(vd, l)
                && aligned(vs2, l + 1)
                && (vd == vs2 || no_overlap(vd, l, vs2, l + 1))
                && sources_ok(vm, Some((vs2, c.sew_log + 1, l + 1)), None)
        }
    };
    if !ok || (!vm && vd == 0) {
        return Sys::Illegal;
    }
    let old = Regs::of(st);
    let w = 2 * n;
    for k in c.vstart..c.vl {
        if !active(&old, vm, k) {
            continue;
        }
        let (v, out) = match kind {
            0 => {
                let a = old.get(vs2, k, sew);
                let v = match op {
                    0 | 6 => fp.to_int(p, a, n, false),
                    1 | 7 => fp.to_int(p, a, n, true),
                    2 => fp.from_int(p, a, n, false),
                    _ => fp.from_int(p, a, n, true),
                };
                (v, sew)
            }
            1 => {
                let a = old.get(vs2, k, sew);
                let v = match op {
                    0 | 6 => fp.to_int(p, a, w, false),
                    1 | 7 => fp.to_int(p, a, w, true),
                    2 => fp.from_int(p, a, n, false),
                    3 => fp.from_int(p, a, n, true),
                    _ => fp.convert(p, wider(p), a),
                };
                (v, 2 * sew)
            }
            _ => {
                let a = old.get(vs2, k, 2 * sew);
                let v = match op {
                    0 | 6 => fp.to_int(p, a, n, false),
                    1 | 7 => fp.to_int(p, a, n, true),
                    2 => fp.from_int(p, a, w, false),
                    3 => fp.from_int(p, a, w, true),
                    4 => fp.convert(wider(p), p, a),
                    // vfncvt.rod.f.f.w: rounded toward zero, the lowest bit set if inexact (round to odd)
                    _ => {
                        let before = fp.flags;
                        fp.flags = 0;
                        fp.rm = Round::TowardZero;
                        let v = fp.convert(wider(p), p, a);
                        let inexact = fp.flags & fpu::flag::NX != 0;
                        fp.flags |= before;
                        fp.rm = saved;
                        if inexact && !p.is_nan(v) && !p.is_inf(v) {
                            v | 1
                        } else {
                            v
                        }
                    }
                };
                (v, sew)
            }
        };
        r.set(vd, k, out, v & mask_of(8 * out));
    }
    fp.rm = saved;
    if fp.flags != 0 {
        st.fcsr |= fp.flags;
        st.fs_dirty();
    }
    done(st, r)
}

/// vfrsqrt7: the estimate of 1 / sqrt(a) to 7 bits.
fn rsqrt7(fp: &mut Fpu, p: Prec, a: u64) -> u64 {
    let (eb, mb) = match p {
        Prec::H => (5, 10),
        Prec::S => (8, 23),
        Prec::D => (11, 52),
    };
    let neg = p.is_neg(a);
    if p.is_nan(a) {
        if p.is_snan(a) {
            fp.raise(fpu::flag::NV);
        }
        return p.nan();
    }
    if p.is_zero(a) {
        fp.raise(fpu::flag::DZ);
        return p.inf(neg);
    }
    if neg {
        fp.raise(fpu::flag::NV);
        return p.nan();
    }
    if p.is_inf(a) {
        return 0;
    }
    let bias = (1i64 << (eb - 1)) - 1;
    let mut exp = ((a >> mb) & ((1 << eb) - 1)) as i64;
    let mut sig = a & ((1 << mb) - 1);
    if exp == 0 {
        // (normalized: the leading one shifted out)
        while sig & (1 << mb) == 0 {
            sig <<= 1;
            exp -= 1;
        }
        sig &= (1 << mb) - 1;
    }
    let idx = (((exp & 1) as usize) << 6) | (sig >> (mb - 6)) as usize;
    let out_sig = (RSQRT7[idx] as u64) << (mb - 7);
    let out_exp = (3 * bias - 1 - exp).div_euclid(2) as u64;
    (out_exp << mb) | out_sig
}

/// vfrec7: the estimate of 1 / a to 7 bits (`frm`: the rounding mode, for the overflowing cases).
fn rec7(fp: &mut Fpu, p: Prec, a: u64, frm: u32) -> u64 {
    let (eb, mb) = match p {
        Prec::H => (5, 10),
        Prec::S => (8, 23),
        Prec::D => (11, 52),
    };
    let neg = p.is_neg(a);
    let sign = if neg { p.sign() } else { 0 };
    if p.is_nan(a) {
        if p.is_snan(a) {
            fp.raise(fpu::flag::NV);
        }
        return p.nan();
    }
    if p.is_inf(a) {
        return sign;
    }
    if p.is_zero(a) {
        fp.raise(fpu::flag::DZ);
        return p.inf(neg);
    }
    let bias = (1i64 << (eb - 1)) - 1;
    let mut exp = ((a >> mb) & ((1 << eb) - 1)) as i64;
    let mut sig = a & ((1 << mb) - 1);
    if exp == 0 {
        while sig & (1 << mb) == 0 {
            sig <<= 1;
            exp -= 1;
        }
        sig &= (1 << mb) - 1;
    }
    let out_exp = 2 * bias - 1 - exp;
    if !(-1..=2 * bias).contains(&out_exp) {
        // (a subnormal input too small: infinity or the greatest finite value, by the rounding mode)
        fp.raise(fpu::flag::NX | fpu::flag::OF);
        let to_inf = match frm {
            // RNE, RMM
            0 | 4 => true,
            // RTZ
            1 => false,
            // RDN: toward minus infinity
            2 => neg,
            // RUP
            _ => !neg,
        };
        return if to_inf {
            p.inf(neg)
        } else {
            p.max_normal(neg)
        };
    }
    let out_sig = (REC7[(sig >> (mb - 7)) as usize] as u64) << (mb - 7);
    if out_exp <= 0 {
        // subnormal: the leading one added, shifted right by 1 - exponent
        let s = ((1u64 << mb) | out_sig) >> (1 - out_exp);
        return sign | s;
    }
    sign | ((out_exp as u64) << mb) | out_sig
}

/// vfrec7's table: the seven high bits of the output significand by the seven of the input's.
const REC7: [u8; 128] = [
    127, 125, 123, 121, 119, 117, 116, 114, 112, 110, 109, 107, 105, 104, 102, 100, 99, 97, 96, 94,
    93, 91, 90, 88, 87, 85, 84, 83, 81, 80, 79, 77, 76, 75, 74, 72, 71, 70, 69, 68, 66, 65, 64, 63,
    62, 61, 60, 59, 58, 57, 56, 55, 54, 53, 52, 51, 50, 49, 48, 47, 46, 45, 44, 43, 42, 41, 40, 40,
    39, 38, 37, 36, 35, 35, 34, 33, 32, 31, 31, 30, 29, 28, 28, 27, 26, 25, 25, 24, 23, 23, 22, 21,
    21, 20, 19, 19, 18, 17, 17, 16, 15, 15, 14, 14, 13, 12, 12, 11, 11, 10, 9, 9, 8, 8, 7, 7, 6, 5,
    5, 4, 4, 3, 3, 2, 2, 1, 1, 0,
];

/// vfrsqrt7's table: by the low bit of the exponent (the upper half when it is 1) and the six high bits of
/// the significand.
const RSQRT7: [u8; 128] = [
    52, 51, 50, 48, 47, 46, 44, 43, 42, 41, 40, 39, 38, 36, 35, 34, 33, 32, 31, 30, 30, 29, 28, 27,
    26, 25, 24, 23, 23, 22, 21, 20, 19, 19, 18, 17, 16, 16, 15, 14, 14, 13, 12, 12, 11, 10, 10, 9,
    9, 8, 7, 7, 6, 6, 5, 4, 4, 3, 3, 2, 2, 1, 1, 0, 127, 125, 123, 121, 119, 118, 116, 114, 113,
    111, 109, 108, 106, 105, 103, 102, 100, 99, 97, 96, 95, 93, 92, 91, 90, 88, 87, 86, 85, 84, 83,
    82, 80, 79, 78, 77, 76, 75, 74, 73, 72, 71, 70, 70, 69, 68, 67, 66, 65, 64, 63, 63, 62, 61, 60,
    59, 59, 58, 57, 56, 56, 55, 54, 53,
];
