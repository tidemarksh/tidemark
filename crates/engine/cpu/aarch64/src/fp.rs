//! Floating point and Advanced SIMD: run directly on the state by the reference meaning (as x86's x87 is). Here:
//! the scalar floating-point instructions and the loads and stores of SIMD and floating-point registers; the
//! Advanced SIMD data processing is in [`crate::simd`]. The arithmetic is [`crate::fpu`]'s.

use crate::arch::ArchState;
use crate::exc::{Exception, Fault, FaultKind};
use crate::fpu::{Fpu, Op, Prec, Rm};
use crate::mem::{Memory, Priv};
use crate::sys::{self, Sys};

pub(crate) fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

pub(crate) fn bit(i: u32, n: u32) -> u32 {
    (i >> n) & 1
}

/// Write the low `bits` of a SIMD register, the rest zero (a scalar write).
pub(crate) fn set_scalar(st: &mut ArchState, n: u32, v: u64, bits: u32) {
    let m = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    st.v[n as usize] = (v & m) as u128;
}

pub(crate) fn scalar(st: &ArchState, n: u32, bits: u32) -> u64 {
    let m = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    st.v[n as usize] as u64 & m
}

pub(crate) fn xreg(st: &ArchState, n: u32) -> u64 {
    if n == 31 { 0 } else { st.x[n as usize] }
}

pub(crate) fn set_xreg(st: &mut ArchState, n: u32, v: u64) {
    if n != 31 {
        st.x[n as usize] = v;
    }
}

/// The floating-point or SIMD instruction `i`.
pub fn exec<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    if !sys::fp_enabled(st) {
        return Sys::Raise {
            exc: sys::fp_trap(),
            next: false,
        };
    }
    // loads and stores (op0 x1x0)
    if bits(i, 27, 27) == 1 && bit(i, 25) == 0 {
        return match load_store(st, mem, i) {
            Ok(true) => Sys::Next,
            Ok(false) => Sys::Undefined,
            Err(e) => Sys::Raise {
                exc: e,
                next: false,
            },
        };
    }
    let mut fpu = Fpu::new(st.fpcr, st.fpsr);
    let r = if bit(i, 28) == 1 && bit(i, 30) == 0 {
        scalar_fp(st, &mut fpu, i)
    } else {
        crate::simd::exec(st, &mut fpu, i)
    };
    if r {
        st.fpsr = fpu.fpsr;
        Sys::Next
    } else {
        Sys::Undefined
    }
}

fn ftype(i: u32) -> Option<Prec> {
    match bits(i, 23, 22) {
        0 => Some(Prec::S),
        1 => Some(Prec::D),
        3 => Some(Prec::H),
        _ => None,
    }
}

/// VFPExpandImm: the 8-bit immediate of FMOV as a value of the format.
pub(crate) fn expand_imm(p: Prec, imm8: u32) -> u64 {
    let sign = (imm8 >> 7) as u64;
    let b6 = (imm8 >> 6 & 1) as u64;
    let low = (imm8 & 0x3f) as u64;
    match p {
        Prec::H => {
            (sign << 15) | ((b6 ^ 1) << 14) | (if b6 == 1 { 0b11 } else { 0 } << 12) | (low << 6)
        }
        Prec::S => {
            (sign << 31) | ((b6 ^ 1) << 30) | (if b6 == 1 { 0x1f } else { 0 } << 25) | (low << 19)
        }
        Prec::D => {
            (sign << 63) | ((b6 ^ 1) << 62) | (if b6 == 1 { 0xff } else { 0 } << 54) | (low << 48)
        }
    }
}

fn cond_holds(st: &ArchState, cc: u32) -> bool {
    crate::exec::cond_holds(cc, st.pstate.nzcv)
}

/// The scalar floating-point instructions (op0 x0x1). `false`: undefined.
fn scalar_fp(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let rm = bits(i, 20, 16);
    let sf = bit(i, 31);
    if bit(i, 29) != 0 {
        return false;
    }
    // data processing (3 source)
    if bit(i, 24) == 1 {
        let Some(p) = ftype(i) else { return false };
        if sf != 0 || p == Prec::H {
            return false;
        }
        let ra = bits(i, 14, 10);
        let n = scalar(st, rn, p.bits());
        let m = scalar(st, rm, p.bits());
        let a = scalar(st, ra, p.bits());
        let neg = |v: u64| v ^ p.sign();
        let r = match (bit(i, 21), bit(i, 15)) {
            (0, 0) => fpu.mul_add(p, a, n, m),
            (0, _) => fpu.mul_add(p, a, neg(n), m),
            (_, 0) => fpu.mul_add(p, neg(a), neg(n), m),
            _ => fpu.mul_add(p, neg(a), n, m),
        };
        set_scalar(st, rd, r, p.bits());
        return true;
    }
    if bit(i, 21) == 0 {
        // conversion between floating point and fixed point
        let Some(p) = ftype(i) else { return false };
        let scale = bits(i, 15, 10);
        if p == Prec::H || (sf == 0 && scale < 32) {
            return false;
        }
        let fbits = 64 - scale;
        let ibits = if sf != 0 { 64 } else { 32 };
        match (bits(i, 20, 19), bits(i, 18, 16)) {
            (0b11, 0b000) | (0b11, 0b001) => {
                let v = fpu.to_fixed(
                    p,
                    scalar(st, rn, p.bits()),
                    fbits,
                    ibits,
                    bit(i, 16) != 0,
                    Rm::Zero,
                );
                set_xreg(st, rd, v);
            }
            (0b00, 0b010) | (0b00, 0b011) => {
                let v = fpu.from_fixed(p, xreg(st, rn), fbits, ibits, bit(i, 16) != 0);
                set_scalar(st, rd, v, p.bits());
            }
            _ => return false,
        }
        return true;
    }
    match bits(i, 11, 10) {
        0b00 => {
            if bits(i, 15, 10) == 0 {
                return convert_int(st, fpu, i);
            }
            if bits(i, 14, 10) == 0b10000 {
                return dp1(st, fpu, i);
            }
            if bits(i, 13, 10) == 0b1000 {
                // compare
                let Some(p) = ftype(i) else { return false };
                if sf != 0 || p == Prec::H || bits(i, 15, 14) != 0 || bits(i, 2, 0) != 0 {
                    return false;
                }
                let n = scalar(st, rn, p.bits());
                let m = if bit(i, 3) != 0 {
                    0
                } else {
                    scalar(st, rm, p.bits())
                };
                st.pstate.nzcv = fpu.compare(p, n, m, bit(i, 4) != 0);
                return true;
            }
            if bits(i, 12, 10) == 0b100 {
                // FMOV (immediate)
                let Some(p) = ftype(i) else { return false };
                if sf != 0 || p == Prec::H || bits(i, 9, 5) != 0 {
                    return false;
                }
                set_scalar(st, rd, expand_imm(p, bits(i, 20, 13)), p.bits());
                return true;
            }
            false
        }
        // conditional compare
        0b01 => {
            let Some(p) = ftype(i) else { return false };
            if sf != 0 || p == Prec::H {
                return false;
            }
            if cond_holds(st, bits(i, 15, 12)) {
                let n = scalar(st, rn, p.bits());
                let m = scalar(st, rm, p.bits());
                st.pstate.nzcv = fpu.compare(p, n, m, bit(i, 4) != 0);
            } else {
                st.pstate.nzcv = bits(i, 3, 0) << 28;
            }
            true
        }
        // data processing (2 source)
        0b10 => {
            let Some(p) = ftype(i) else { return false };
            if sf != 0 || p == Prec::H {
                return false;
            }
            let n = scalar(st, rn, p.bits());
            let m = scalar(st, rm, p.bits());
            let r = match bits(i, 15, 12) {
                0b0000 => fpu.op(Op::Mul, p, n, m),
                0b0001 => fpu.op(Op::Div, p, n, m),
                0b0010 => fpu.op(Op::Add, p, n, m),
                0b0011 => fpu.op(Op::Sub, p, n, m),
                0b0100 => fpu.max_min(p, n, m, true, false),
                0b0101 => fpu.max_min(p, n, m, false, false),
                0b0110 => fpu.max_min(p, n, m, true, true),
                0b0111 => fpu.max_min(p, n, m, false, true),
                0b1000 => fpu.op(Op::Mul, p, n, m) ^ p.sign(),
                _ => return false,
            };
            set_scalar(st, rd, r, p.bits());
            true
        }
        // conditional select
        _ => {
            let Some(p) = ftype(i) else { return false };
            if sf != 0 || p == Prec::H {
                return false;
            }
            let pick = if cond_holds(st, bits(i, 15, 12)) {
                rn
            } else {
                rm
            };
            let v = scalar(st, pick, p.bits());
            set_scalar(st, rd, v, p.bits());
            true
        }
    }
}

/// Data processing (1 source).
fn dp1(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let Some(p) = ftype(i) else { return false };
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    if bit(i, 31) != 0 {
        return false;
    }
    let opcode = bits(i, 20, 15);
    let n = scalar(st, rn, p.bits());
    // FCVT: between formats (from half too, which needs no half-precision arithmetic)
    if opcode >> 2 == 0b0001 {
        let to = match opcode & 3 {
            0 => Prec::S,
            1 => Prec::D,
            3 => Prec::H,
            _ => return false,
        };
        if to == p {
            return false;
        }
        let r = fpu.convert(p, to, n);
        set_scalar(st, rd, r, to.bits());
        return true;
    }
    if p == Prec::H {
        return false;
    }
    let cur = fpu.rmode();
    let r = match opcode {
        0b000000 => n,
        0b000001 => n & !p.sign(),
        0b000010 => n ^ p.sign(),
        0b000011 => fpu.sqrt(p, n),
        0b001000 => fpu.round_int(p, n, Rm::Nearest, false),
        0b001001 => fpu.round_int(p, n, Rm::PlusInf, false),
        0b001010 => fpu.round_int(p, n, Rm::MinusInf, false),
        0b001011 => fpu.round_int(p, n, Rm::Zero, false),
        0b001100 => fpu.round_int(p, n, Rm::Away, false),
        0b001110 => fpu.round_int(p, n, cur, true),
        0b001111 => fpu.round_int(p, n, cur, false),
        _ => return false,
    };
    set_scalar(st, rd, r, p.bits());
    true
}

/// Conversion between floating point and integer, and FMOV between general and SIMD registers.
fn convert_int(st: &mut ArchState, fpu: &mut Fpu, i: u32) -> bool {
    let sf = bit(i, 31);
    let rd = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    let rmode = bits(i, 20, 19);
    let opcode = bits(i, 18, 16);
    let ibits = if sf != 0 { 64 } else { 32 };
    let t = bits(i, 23, 22);
    // FMOV Xd, Vn.D[1] and FMOV Vd.D[1], Xn
    if t == 0b10 {
        if sf == 0 || rmode != 0b01 {
            return false;
        }
        match opcode {
            0b110 => set_xreg(st, rd, (st.v[rn as usize] >> 64) as u64),
            0b111 => {
                let lo = st.v[rd as usize] as u64 as u128;
                st.v[rd as usize] = lo | (xreg(st, rn) as u128) << 64;
            }
            _ => return false,
        }
        return true;
    }
    let Some(p) = ftype(i) else { return false };
    if p == Prec::H {
        // (half precision with general registers needs FP16)
        return false;
    }
    match opcode {
        0b000 | 0b001 | 0b100 | 0b101 => {
            let rm = match (opcode >> 2, rmode) {
                (1, 0) => Rm::Away,
                (1, _) => return false,
                (_, 0) => Rm::Nearest,
                (_, 1) => Rm::PlusInf,
                (_, 2) => Rm::MinusInf,
                _ => Rm::Zero,
            };
            let v = fpu.to_fixed(p, scalar(st, rn, p.bits()), 0, ibits, opcode & 1 != 0, rm);
            set_xreg(st, rd, v);
        }
        0b010 | 0b011 => {
            if rmode != 0 {
                return false;
            }
            let v = fpu.from_fixed(p, xreg(st, rn), 0, ibits, opcode & 1 != 0);
            set_scalar(st, rd, v, p.bits());
        }
        0b110 | 0b111 => {
            // FMOV between a general register and a register of the same size
            if rmode != 0 || ibits != p.bits() {
                return false;
            }
            if opcode == 0b110 {
                set_xreg(st, rd, scalar(st, rn, p.bits()));
            } else {
                set_scalar(st, rd, xreg(st, rn), p.bits());
            }
        }
        _ => return false,
    }
    true
}

/// The base of a load or store: Xn or SP (checked for alignment when SCTLR_EL1 asks).
pub(crate) fn base(st: &ArchState, rn: u32) -> Result<u64, Exception> {
    if rn != 31 {
        return Ok(st.x[rn as usize]);
    }
    let sp = st.sp();
    let check = if st.pstate.el == 0 { 1 << 4 } else { 1 << 3 };
    if st.sys.sctlr_el1 & check != 0 && sp & 15 != 0 {
        return Err(Exception {
            ec: crate::exc::ec::SP_ALIGN,
            iss: 0,
            far: None,
        });
    }
    Ok(sp)
}

pub(crate) fn set_base(st: &mut ArchState, rn: u32, v: u64) {
    if rn == 31 {
        st.set_sp(v)
    } else {
        st.x[rn as usize] = v
    }
}

fn fault(st: &ArchState, f: Fault) -> Exception {
    Exception::from_fault(f, st.pstate.el)
}

fn check_align(st: &ArchState, addr: u64, size: u64, write: bool) -> Result<(), Exception> {
    if st.sys.sctlr_el1 & 2 != 0 && !addr.is_multiple_of(size) {
        return Err(fault(
            st,
            Fault {
                kind: FaultKind::Alignment,
                va: addr,
                write,
                fetch: false,
            },
        ));
    }
    Ok(())
}

pub(crate) fn read<M: Memory + ?Sized>(
    st: &ArchState,
    mem: &mut M,
    addr: u64,
    size: u32,
) -> Result<u128, Exception> {
    check_align(st, addr, size as u64, false)?;
    let mut b = [0u8; 16];
    mem.read(st, addr, &mut b[..size as usize], Priv::Current)
        .map_err(|f| fault(st, f))?;
    Ok(u128::from_le_bytes(b))
}

pub(crate) fn write<M: Memory + ?Sized>(
    st: &ArchState,
    mem: &mut M,
    addr: u64,
    size: u32,
    v: u128,
) -> Result<(), Exception> {
    check_align(st, addr, size as u64, true)?;
    mem.write(st, addr, &v.to_le_bytes()[..size as usize], Priv::Current)
        .map_err(|f| fault(st, f))
}

fn sx(v: u32, n: u32) -> i64 {
    let s = 64 - n;
    ((v as i64) << s) >> s
}

/// Loads and stores of SIMD and floating-point registers. `Ok(false)`: undefined.
fn load_store<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
) -> Result<bool, Exception> {
    let rt = bits(i, 4, 0);
    let rn = bits(i, 9, 5);
    // Advanced SIMD structures: 0 Q 0011 0 ...
    if bit(i, 31) == 0 && bits(i, 29, 25) == 0b00110 {
        return crate::simd::structures(st, mem, i);
    }
    match bits(i, 29, 27) {
        // load register (literal)
        0b011 if bits(i, 25, 24) == 0 => {
            let size = match bits(i, 31, 30) {
                0 => 4,
                1 => 8,
                2 => 16,
                _ => return Ok(false),
            };
            let addr = st.pc.wrapping_add((sx(bits(i, 23, 5), 19) << 2) as u64);
            let v = read(st, mem, addr, size)?;
            st.v[rt as usize] = v;
            Ok(true)
        }
        // load/store pair
        0b101 => {
            let size: u32 = match bits(i, 31, 30) {
                0 => 4,
                1 => 8,
                2 => 16,
                _ => return Ok(false),
            };
            let mode = bits(i, 25, 23);
            if mode > 3 {
                return Ok(false);
            }
            let l = bit(i, 22) != 0;
            let rt2 = bits(i, 14, 10);
            let b = base(st, rn)?;
            let off = sx(bits(i, 21, 15), 7) * size as i64;
            let shifted = b.wrapping_add(off as u64);
            let addr = if mode == 0b001 { b } else { shifted };
            let addr2 = addr.wrapping_add(size as u64);
            if l {
                let v1 = read(st, mem, addr, size)?;
                let v2 = read(st, mem, addr2, size)?;
                st.v[rt as usize] = v1;
                st.v[rt2 as usize] = v2;
            } else {
                let m = if size == 16 {
                    u128::MAX
                } else {
                    (1u128 << (size * 8)) - 1
                };
                let (v1, v2) = (st.v[rt as usize] & m, st.v[rt2 as usize] & m);
                write(st, mem, addr, size, v1)?;
                write(st, mem, addr2, size, v2)?;
            }
            if mode == 0b001 || mode == 0b011 {
                set_base(st, rn, shifted);
            }
            Ok(true)
        }
        0b111 => {
            let size_opc = (bits(i, 31, 30), bits(i, 23, 22));
            let (size, load): (u32, bool) = match size_opc {
                (0, 0) => (1, false),
                (0, 1) => (1, true),
                (0, 2) => (16, false),
                (0, 3) => (16, true),
                (1, 0) => (2, false),
                (1, 1) => (2, true),
                (2, 0) => (4, false),
                (2, 1) => (4, true),
                (3, 0) => (8, false),
                (3, 1) => (8, true),
                _ => return Ok(false),
            };
            let scale = size.trailing_zeros();
            let (addr, wb) = if bit(i, 24) != 0 {
                let b = base(st, rn)?;
                (b.wrapping_add((bits(i, 21, 10) as u64) << scale), None)
            } else if bit(i, 21) == 0 {
                let mode = bits(i, 11, 10);
                // (the unprivileged form has no SIMD register version)
                if mode == 0b10 {
                    return Ok(false);
                }
                let b = base(st, rn)?;
                let a = b.wrapping_add(sx(bits(i, 20, 12), 9) as u64);
                match mode {
                    0b00 => (a, None),
                    0b01 => (b, Some(a)),
                    _ => (a, Some(a)),
                }
            } else if bits(i, 11, 10) == 0b10 {
                let option = bits(i, 15, 13);
                if option & 2 == 0 {
                    return Ok(false);
                }
                let b = base(st, rn)?;
                let m = xreg(st, bits(i, 20, 16));
                let ext = match option {
                    0b010 => m & 0xffff_ffff,
                    0b110 => m as u32 as i32 as i64 as u64,
                    _ => m,
                };
                let amount = if bit(i, 12) != 0 { scale } else { 0 };
                (b.wrapping_add(ext << amount), None)
            } else {
                return Ok(false);
            };
            if load {
                let v = read(st, mem, addr, size)?;
                st.v[rt as usize] = v;
            } else {
                let m = if size == 16 {
                    u128::MAX
                } else {
                    (1u128 << (size * 8)) - 1
                };
                let v = st.v[rt as usize] & m;
                write(st, mem, addr, size, v)?;
            }
            if let Some(a) = wb {
                set_base(st, rn, a);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
