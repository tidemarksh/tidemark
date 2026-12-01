//! The forms of the most common instructions the stage runs itself (as AArch64's and x86-64's stages do): decoded
//! once, when a block is made, into a record, and run on the state directly; their loads and stores go straight to the
//! guest's memory where the inline table of translations has the page (the one translated code uses). Anything else,
//! and any access the table does not have, is the reference's ([`crate::step::execute`]), which then runs the
//! instruction from the start: a form changes nothing until it knows it can finish.
//!
//! `tests` runs every form against the reference on random states and memory.

use crate::arch::ArchState;
use crate::exec::{bin_eval, cmp_eval, sext};
use crate::ops::{Bin, Cmp, W};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum K {
    /// the reference's
    #[default]
    Ref,
    /// an operation of rs1 and `imm` (OP-IMM, OP-IMM-32): `bin`, `w`; SLTI and SLTIU as `cmp`
    Imm,
    /// an operation of rs1 and rs2 (OP, OP-32, and MUL)
    Reg,
    /// a comparison of rs1 with `imm` or rs2 into rd (SLT, SLTU, SLTI, SLTIU): `cmp`, `reg`
    Set,
    /// LUI: `imm`; AUIPC: `imm` from the PC (`pc_rel`)
    Upper,
    /// a load of `size` bytes, `signed`
    Load,
    Store,
    /// a conditional branch to the PC plus `imm`
    Branch,
    /// JAL to the PC plus `imm`
    Jal,
    /// JALR to rs1 plus `imm`
    Jalr,
}

/// One instruction, decoded. The fields' meanings are the kind's.
#[derive(Clone, Copy, Debug, Default)]
pub struct Op {
    pub k: K,
    /// the instruction's length (2: compressed)
    pub len: u8,
    rd: u8,
    rs1: u8,
    rs2: u8,
    bin: u8,
    w32: bool,
    cmp: u8,
    reg: bool,
    pc_rel: bool,
    size: u8,
    signed: bool,
    imm: i64,
}

const BINS: [Bin; 12] = [
    Bin::Add,
    Bin::Sub,
    Bin::Sll,
    Bin::Srl,
    Bin::Sra,
    Bin::And,
    Bin::Or,
    Bin::Xor,
    Bin::Mul,
    Bin::Rol,
    Bin::Ror,
    Bin::Add,
];
const CMPS: [Cmp; 6] = [Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Ge, Cmp::LtU, Cmp::GeU];

fn bin_index(b: Bin) -> u8 {
    BINS.iter().position(|x| *x == b).unwrap() as u8
}

fn cmp_index(c: Cmp) -> u8 {
    CMPS.iter().position(|x| *x == c).unwrap() as u8
}

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// The form of the instruction `raw` (as fetched; a compressed one expanded here).
pub fn decode(raw: u32) -> Op {
    let Some((i, len)) = super::decode(raw) else {
        return Op::default();
    };
    let mut op = Op {
        len: len as u8,
        rd: bits(i, 11, 7) as u8,
        rs1: bits(i, 19, 15) as u8,
        rs2: bits(i, 24, 20) as u8,
        ..Op::default()
    };
    let (f3, f7) = (bits(i, 14, 12), bits(i, 31, 25));
    let imm_i = crate::sem::imm_i(i);
    let shamt = bits(i, 25, 20) as i64;
    let imm = |op: &mut Op, k: K, b: Bin, w32: bool, imm: i64| {
        op.k = k;
        op.bin = bin_index(b);
        op.w32 = w32;
        op.imm = imm;
    };
    match i & 0x7f {
        0x13 => match (f3, bits(i, 31, 26)) {
            (0, _) => imm(&mut op, K::Imm, Bin::Add, false, imm_i),
            (4, _) => imm(&mut op, K::Imm, Bin::Xor, false, imm_i),
            (6, _) => imm(&mut op, K::Imm, Bin::Or, false, imm_i),
            (7, _) => imm(&mut op, K::Imm, Bin::And, false, imm_i),
            (1, 0) => imm(&mut op, K::Imm, Bin::Sll, false, shamt),
            (5, 0) => imm(&mut op, K::Imm, Bin::Srl, false, shamt),
            (5, 0b010000) => imm(&mut op, K::Imm, Bin::Sra, false, shamt),
            (2 | 3, _) => {
                op.k = K::Set;
                op.cmp = cmp_index(if f3 == 2 { Cmp::Lt } else { Cmp::LtU });
                op.imm = imm_i;
            }
            _ => {}
        },
        0x1b => match (f3, f7) {
            (0, _) => imm(&mut op, K::Imm, Bin::Add, true, imm_i),
            (1, 0) => imm(&mut op, K::Imm, Bin::Sll, true, shamt & 31),
            (5, 0) => imm(&mut op, K::Imm, Bin::Srl, true, shamt & 31),
            (5, 0x20) => imm(&mut op, K::Imm, Bin::Sra, true, shamt & 31),
            _ => {}
        },
        0x33 => match (f7, f3) {
            (0, 0) => imm(&mut op, K::Reg, Bin::Add, false, 0),
            (0x20, 0) => imm(&mut op, K::Reg, Bin::Sub, false, 0),
            (0, 1) => imm(&mut op, K::Reg, Bin::Sll, false, 0),
            (0, 4) => imm(&mut op, K::Reg, Bin::Xor, false, 0),
            (0, 5) => imm(&mut op, K::Reg, Bin::Srl, false, 0),
            (0x20, 5) => imm(&mut op, K::Reg, Bin::Sra, false, 0),
            (0, 6) => imm(&mut op, K::Reg, Bin::Or, false, 0),
            (0, 7) => imm(&mut op, K::Reg, Bin::And, false, 0),
            (1, 0) => imm(&mut op, K::Reg, Bin::Mul, false, 0),
            (0, 2 | 3) => {
                op.k = K::Set;
                op.reg = true;
                op.cmp = cmp_index(if f3 == 2 { Cmp::Lt } else { Cmp::LtU });
            }
            _ => {}
        },
        0x3b => match (f7, f3) {
            (0, 0) => imm(&mut op, K::Reg, Bin::Add, true, 0),
            (0x20, 0) => imm(&mut op, K::Reg, Bin::Sub, true, 0),
            (0, 1) => imm(&mut op, K::Reg, Bin::Sll, true, 0),
            (0, 5) => imm(&mut op, K::Reg, Bin::Srl, true, 0),
            (0x20, 5) => imm(&mut op, K::Reg, Bin::Sra, true, 0),
            (1, 0) => imm(&mut op, K::Reg, Bin::Mul, true, 0),
            _ => {}
        },
        0x37 | 0x17 => {
            op.k = K::Upper;
            op.pc_rel = i & 0x7f == 0x17;
            op.imm = crate::sem::imm_u(i);
        }
        0x03 if f3 != 7 => {
            op.k = K::Load;
            op.size = 1 << (f3 & 3);
            op.signed = f3 < 4 && f3 != 3;
            op.imm = imm_i;
        }
        0x23 if f3 <= 3 => {
            op.k = K::Store;
            op.size = 1 << f3;
            op.imm = crate::sem::imm_s(i);
        }
        0x63 if !matches!(f3, 2 | 3) => {
            op.k = K::Branch;
            op.cmp = cmp_index(
                [
                    Cmp::Eq,
                    Cmp::Ne,
                    Cmp::Eq,
                    Cmp::Eq,
                    Cmp::Lt,
                    Cmp::Ge,
                    Cmp::LtU,
                    Cmp::GeU,
                ][f3 as usize],
            );
            op.imm = crate::sem::imm_b(i);
        }
        0x6f => {
            op.k = K::Jal;
            op.imm = crate::sem::imm_j(i);
        }
        0x67 if f3 == 0 => {
            op.k = K::Jalr;
            op.imm = imm_i;
        }
        _ => {}
    }
    op
}

/// What became of a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    Done,
    /// the reference runs the instruction (nothing was changed)
    Ref,
}

/// The guest's memory as the forms reach it.
pub trait Mem {
    /// Where the `size` bytes at `va` are in the guest memory's store, if they may be read (`write`: written)
    /// directly there.
    fn place(&mut self, va: u64, size: u32, write: bool) -> Option<u64>;
    fn load(&mut self, at: u64, size: u32) -> u64;
    fn store(&mut self, at: u64, size: u32, v: u64);
}

fn set(st: &mut ArchState, r: u8, v: u64) {
    if r != 0 {
        st.x[r as usize] = v;
    }
}

/// Run the form on the state (the PC at the instruction).
#[inline]
pub fn run(op: &Op, st: &mut ArchState, mem: &mut impl Mem) -> Out {
    let x = |r: u8| st.x[r as usize];
    let next = st.pc.wrapping_add(op.len as u64);
    let w = if op.w32 { W::W32 } else { W::W64 };
    match op.k {
        K::Ref => return Out::Ref,
        K::Imm => {
            let v = bin_eval(BINS[op.bin as usize], w, x(op.rs1), op.imm as u64);
            set(st, op.rd, v);
        }
        K::Reg => {
            let v = bin_eval(BINS[op.bin as usize], w, x(op.rs1), x(op.rs2));
            set(st, op.rd, v);
        }
        K::Set => {
            let b = if op.reg { x(op.rs2) } else { op.imm as u64 };
            let v = cmp_eval(CMPS[op.cmp as usize], x(op.rs1), b) as u64;
            set(st, op.rd, v);
        }
        K::Upper => {
            let v = if op.pc_rel {
                st.pc.wrapping_add(op.imm as u64)
            } else {
                op.imm as u64
            };
            set(st, op.rd, v);
        }
        K::Load => {
            let va = x(op.rs1).wrapping_add(op.imm as u64);
            let Some(at) = mem.place(va, op.size as u32, false) else {
                return Out::Ref;
            };
            let v = mem.load(at, op.size as u32);
            set(
                st,
                op.rd,
                if op.signed {
                    sext(v, 8 * op.size as u32)
                } else {
                    v
                },
            );
        }
        K::Store => {
            let va = x(op.rs1).wrapping_add(op.imm as u64);
            let Some(at) = mem.place(va, op.size as u32, true) else {
                return Out::Ref;
            };
            mem.store(at, op.size as u32, x(op.rs2));
        }
        K::Branch => {
            if cmp_eval(CMPS[op.cmp as usize], x(op.rs1), x(op.rs2)) {
                st.pc = st.pc.wrapping_add(op.imm as u64);
                return Out::Done;
            }
        }
        K::Jal => {
            let t = st.pc.wrapping_add(op.imm as u64);
            set(st, op.rd, next);
            st.pc = t;
            return Out::Done;
        }
        K::Jalr => {
            let t = x(op.rs1).wrapping_add(op.imm as u64) & !1;
            set(st, op.rd, next);
            st.pc = t;
            return Out::Done;
        }
    }
    st.pc = next;
    Out::Done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{FlatMem, NoPlatform};
    use crate::step::{Step, execute};

    const BASE: u64 = 0x1000_0000;

    /// The page as the forms reach it: all of it directly.
    struct Direct<'a>(&'a mut Vec<u8>);
    impl Mem for Direct<'_> {
        fn place(&mut self, va: u64, size: u32, _write: bool) -> Option<u64> {
            let o = va.wrapping_sub(BASE);
            (o.checked_add(size as u64)? <= self.0.len() as u64).then_some(o)
        }
        fn load(&mut self, at: u64, size: u32) -> u64 {
            let mut b = [0u8; 8];
            b[..size as usize].copy_from_slice(&self.0[at as usize..][..size as usize]);
            u64::from_le_bytes(b)
        }
        fn store(&mut self, at: u64, size: u32, v: u64) {
            self.0[at as usize..][..size as usize]
                .copy_from_slice(&v.to_le_bytes()[..size as usize]);
        }
    }

    #[test]
    fn every_form_does_what_the_reference_does() {
        let mut s = 0x1234_5678_9abc_def1u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut forms = 0;
        for _ in 0..200_000 {
            // a random instruction of the common opcodes, or a random compressed one
            let r = next();
            let raw = if r & 3 == 0 {
                // (a compressed one: its low bits not 11)
                let c = (r >> 8) as u16 as u32;
                if c & 3 == 3 { c & !1 } else { c }
            } else {
                let opc = [
                    0x13, 0x1b, 0x33, 0x3b, 0x37, 0x17, 0x03, 0x23, 0x63, 0x6f, 0x67,
                ][(r >> 4) as usize % 11];
                ((r >> 16) as u32 & !0x7f) | opc
            };
            let op = decode(raw);
            if op.k == K::Ref {
                continue;
            }
            let mut st = ArchState::default();
            for x in st.x.iter_mut().skip(1) {
                *x = match next() % 3 {
                    0 => BASE + next() % 4096,
                    1 => next() % 64,
                    _ => next(),
                };
            }
            st.pc = BASE + 2 * (next() % 2048);
            let page: Vec<u8> = (0..4096).map(|_| next() as u8).collect();
            let (mut a, mut b) = (st.clone(), st.clone());
            let mut pa = page.clone();
            let out = run(&op, &mut a, &mut Direct(&mut pa));
            let mut fm = FlatMem {
                base: BASE,
                bytes: page.clone(),
                platform: NoPlatform,
            };
            let len = crate::rvc::length(raw as u16);
            let step = execute(&mut b, &mut fm, raw, len, &mut Vec::new());
            if out == Out::Ref {
                continue;
            }
            forms += 1;
            assert_eq!(step, Step::Done, "{raw:#x}");
            assert_eq!(a, b, "{raw:#x}: {op:?}");
            assert_eq!(pa, fm.bytes, "{raw:#x}");
        }
        assert!(forms > 50_000, "{forms}");
    }
}
