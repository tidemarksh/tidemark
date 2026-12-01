//! The floating-point instructions (F, D, Zfh with Zfhmin, Zfa): loads and stores, arithmetic, the fused
//! multiply-adds, conversions, moves, comparisons, classification, as functions of an [`ArchState`] and the memory.
//! The arithmetic is [`crate::fpu`]'s.

use crate::arch::{ArchState, sstatus};
use crate::exc::Exception;
use crate::fpu::{self, Cmp, Fpu, Op, Prec};
use crate::mem::Memory;
use crate::sys::Sys;

pub fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Whether `i` is a floating-point instruction (not a vector one, which shares the load and store opcodes).
pub fn is_fp(i: u32) -> bool {
    match i & 0x7f {
        0x07 | 0x27 => matches!(bits(i, 14, 12), 1..=3),
        0x43 | 0x47 | 0x4b | 0x4f | 0x53 => true,
        _ => false,
    }
}

/// The format of an instruction's fmt field (bits 26..25): S, D, H (Q is not offered).
fn fmt(i: u32) -> Option<Prec> {
    match bits(i, 26, 25) {
        0 => Some(Prec::S),
        1 => Some(Prec::D),
        2 => Some(Prec::H),
        _ => None,
    }
}

/// The format a load or store's width names.
fn width(f3: u32) -> Prec {
    match f3 {
        1 => Prec::H,
        2 => Prec::S,
        _ => Prec::D,
    }
}

/// The rounding mode an instruction's rm field says (7: `fcsr.frm`); `None` for a reserved one.
pub fn rounding(st: &ArchState, rm: u32) -> Option<rustc_apfloat::Round> {
    let rm = if rm == 7 { st.frm() } else { rm };
    fpu::round_of(rm)
}

/// The floating-point unit is on (`sstatus.FS` is not Off).
pub fn enabled(st: &ArchState) -> bool {
    st.fs() != sstatus::OFF
}

fn set_f(st: &mut ArchState, rd: u32, p: Prec, v: u64) {
    st.f[rd as usize] = p.boxed(v);
    st.fs_dirty();
}

fn set_x(st: &mut ArchState, rd: u32, v: u64) {
    if rd != 0 {
        st.x[rd as usize] = v;
    }
}

/// The flags an operation raised, accrued in `fflags`.
fn accrue(st: &mut ArchState, f: &Fpu) {
    if f.flags & !st.fcsr & 0x1f != 0 {
        st.fcsr |= f.flags & 0x1f;
        st.fs_dirty();
    }
}

/// Run the floating-point instruction `i`.
pub fn exec<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    if !enabled(st) {
        return Sys::Illegal;
    }
    let rd = bits(i, 11, 7);
    let rs1 = bits(i, 19, 15);
    let rs2 = bits(i, 24, 20);
    let f3 = bits(i, 14, 12);
    match i & 0x7f {
        0x07 => {
            let p = width(f3);
            let addr = st.x[rs1 as usize].wrapping_add(crate::sem::imm_i(i) as u64);
            let mut b = [0u8; 8];
            let n = (p.bits() / 8) as usize;
            if let Err(f) = mem.read(st, addr, &mut b[..n]) {
                return Sys::Raise(Exception::from_fault(f));
            }
            set_f(st, rd, p, u64::from_le_bytes(b));
            Sys::Next
        }
        0x27 => {
            let p = width(f3);
            let addr = st.x[rs1 as usize].wrapping_add(crate::sem::imm_s(i) as u64);
            let n = (p.bits() / 8) as usize;
            let v = st.f[rs2 as usize];
            if let Err(f) = mem.write(st, addr, &v.to_le_bytes()[..n]) {
                return Sys::Raise(Exception::from_fault(f));
            }
            Sys::Next
        }
        0x43 | 0x47 | 0x4b | 0x4f => {
            let Some(p) = fmt(i) else { return Sys::Illegal };
            let Some(rm) = rounding(st, f3) else {
                return Sys::Illegal;
            };
            let rs3 = bits(i, 31, 27);
            let (a, b, c) = (
                p.unbox(st.f[rs1 as usize]),
                p.unbox(st.f[rs2 as usize]),
                p.unbox(st.f[rs3 as usize]),
            );
            let (neg_product, neg_addend) = match i & 0x7f {
                0x43 => (false, false),
                0x47 => (false, true),
                0x4b => (true, false),
                _ => (true, true),
            };
            let mut f = Fpu::new(rm);
            let r = f.mul_add(p, a, b, c, neg_product, neg_addend);
            accrue(st, &f);
            set_f(st, rd, p, r);
            Sys::Next
        }
        _ => op_fp(st, i),
    }
}

/// OP-FP.
fn op_fp(st: &mut ArchState, i: u32) -> Sys {
    let rd = bits(i, 11, 7);
    let rs1 = bits(i, 19, 15);
    let rs2 = bits(i, 24, 20);
    let f3 = bits(i, 14, 12);
    let f5 = bits(i, 31, 27);
    let Some(p) = fmt(i) else { return Sys::Illegal };
    let a = p.unbox(st.f[rs1 as usize]);
    let b = p.unbox(st.f[rs2 as usize]);
    // the instructions whose rm field is a rounding mode
    let rounded = matches!(
        f5,
        0b00000 | 0b00001 | 0b00010 | 0b00011 | 0b01011 | 0b01000 | 0b11000 | 0b11010
    );
    let rm = if rounded {
        match rounding(st, f3) {
            Some(rm) => rm,
            None => return Sys::Illegal,
        }
    } else {
        rustc_apfloat::Round::NearestTiesToEven
    };
    let mut f = Fpu::new(rm);
    match f5 {
        0b00000..=0b00011 => {
            let op = [Op::Add, Op::Sub, Op::Mul, Op::Div][f5 as usize];
            let r = f.op(op, p, a, b);
            accrue(st, &f);
            set_f(st, rd, p, r);
        }
        0b01011 if rs2 == 0 => {
            let r = f.sqrt(p, a);
            accrue(st, &f);
            set_f(st, rd, p, r);
        }
        0b00100 => {
            let s = p.sign();
            let sign = match f3 {
                0 => b & s,
                1 => !b & s,
                2 => (a ^ b) & s,
                _ => return Sys::Illegal,
            };
            set_f(st, rd, p, (a & !s) | sign);
        }
        0b00101 => {
            let (max, m) = match f3 {
                0 => (false, false),
                1 => (true, false),
                2 => (false, true),
                3 => (true, true),
                _ => return Sys::Illegal,
            };
            let r = f.min_max(p, a, b, max, m);
            accrue(st, &f);
            set_f(st, rd, p, r);
        }
        0b01000 => {
            let r = match rs2 {
                // FROUND, FROUNDNX (Zfa)
                4 | 5 => f.round_int(p, a, rs2 == 5),
                _ => {
                    let from = match rs2 {
                        0 => Prec::S,
                        1 => Prec::D,
                        2 => Prec::H,
                        _ => return Sys::Illegal,
                    };
                    if from == p {
                        return Sys::Illegal;
                    }
                    f.convert(from, p, from.unbox(st.f[rs1 as usize]))
                }
            };
            accrue(st, &f);
            set_f(st, rd, p, r);
        }
        0b10100 => {
            let (c, quiet) = match f3 {
                2 => (Cmp::Eq, true),
                1 => (Cmp::Lt, false),
                0 => (Cmp::Le, false),
                // FLTQ, FLEQ (Zfa)
                5 => (Cmp::Lt, true),
                4 => (Cmp::Le, true),
                _ => return Sys::Illegal,
            };
            let r = f.compare(p, a, b, c, quiet) as u64;
            accrue(st, &f);
            set_x(st, rd, r);
        }
        0b11000 => {
            let r = match rs2 {
                0 => f.to_int(p, a, 32, true),
                1 => f.to_int(p, a, 32, false),
                2 => f.to_int(p, a, 64, true),
                3 => f.to_int(p, a, 64, false),
                // FCVTMOD.W.D (Zfa): rounding toward zero only
                8 if p == Prec::D && f3 == 1 => f.fcvtmod(a),
                _ => return Sys::Illegal,
            };
            accrue(st, &f);
            set_x(st, rd, r);
        }
        0b11010 => {
            let v = st.x[rs1 as usize];
            let r = match rs2 {
                0 => f.from_int(p, v, 32, true),
                1 => f.from_int(p, v, 32, false),
                2 => f.from_int(p, v, 64, true),
                3 => f.from_int(p, v, 64, false),
                _ => return Sys::Illegal,
            };
            accrue(st, &f);
            set_f(st, rd, p, r);
        }
        0b11100 if rs2 == 0 => match f3 {
            // FMV.X.fmt: the register's low bits, sign-extended (not unboxed)
            0 => {
                let v = st.f[rs1 as usize] & p.mask();
                set_x(st, rd, crate::exec::sext(v, p.bits()));
            }
            1 => set_x(st, rd, fpu::classify(p, a)),
            _ => return Sys::Illegal,
        },
        0b11110 if f3 == 0 => match rs2 {
            // FMV.fmt.X
            0 => set_f(st, rd, p, st.x[rs1 as usize] & p.mask()),
            // FLI (Zfa)
            1 => set_f(st, rd, p, fpu::fli(p, rs1)),
            _ => return Sys::Illegal,
        },
        _ => return Sys::Illegal,
    }
    Sys::Next
}
