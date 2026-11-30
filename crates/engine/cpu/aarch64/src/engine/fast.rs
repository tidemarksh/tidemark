//! The forms of the most common instructions the stage runs itself (as x86-64's `blocks.rs`): decoded once, when a
//! block is made, into a record, and run on the state directly; their loads and stores go straight to the guest's
//! memory where the inline table of translations has the page (the one translated code uses). Anything else, and any
//! access the table does not have, is the reference's ([`crate::step::execute`]), which then runs the instruction
//! from the start: a form changes nothing until it knows it can finish.
//!
//! `tests` runs every form against the reference on random states and memory.

use crate::arch::ArchState;
use crate::exec::{add_with_flags, cond_holds};
use crate::fp::{bit, bits};
use crate::ops::W;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum K {
    /// the reference's
    #[default]
    Ref,
    /// ADD, SUB, ADDS, SUBS (immediate): `imm`
    AddImm,
    /// ADD, SUB, ADDS, SUBS (shifted register)
    AddReg,
    /// AND, BIC, ORR, ORN, EOR, EON, ANDS, BICS (shifted register)
    LogReg,
    /// AND, ORR, EOR, ANDS (immediate): `imm`
    LogImm,
    /// MOVN, MOVZ, MOVK: `imm` (the 16 bits, shifted)
    Mov,
    /// ADR, ADRP: `imm` (the offset from the PC, or from its page)
    Adr,
    /// SBFM, UBFM: `imm` = wmask, `imm2` = tmask
    Bfm,
    /// CSEL, CSINC, CSINV, CSNEG
    Csel,
    /// LDR, STR and their sign-extending and narrow forms, every addressing form but the register offset
    Mem,
    /// LDP, STP, LDPSW
    Pair,
    /// B, BL: `imm` (the offset of the target)
    B,
    /// B.cond, CBZ, CBNZ, TBZ, TBNZ: `imm` (the offset of the target)
    CondB,
    /// BR, BLR, RET
    BrReg,
}

/// One instruction, decoded. The fields' meanings are the kind's.
#[derive(Clone, Copy, Debug, Default)]
pub struct Op {
    pub k: K,
    /// 64-bit
    sf: bool,
    /// sets the flags; for `Mem` and `Pair`: a load
    s: bool,
    /// subtract (AddImm, AddReg); the operation (LogReg, LogImm: opc; Mov: opc; Bfm: signed; Csel: op, op2)
    op: u8,
    rd: u8,
    rn: u8,
    rm: u8,
    /// Pair: the second register; Csel: the condition; CondB: the condition / the bit / the kind
    r2: u8,
    /// shift type and amount (AddReg, LogReg; LogReg's N in bit 7 of `sh`); Mem, Pair: the access's bytes in `amt`
    sh: u8,
    amt: u8,
    /// Mem, Pair: 0 none, 1 post-index, 2 pre-index; sign extension: `ext` 0 none, 1 to 64, 2 to 32
    wb: u8,
    ext: u8,
    imm: u64,
    imm2: u64,
}

/// The guest's memory as a form reaches it: where the `size` bytes at `va` are (`write`: to be written), or None
/// (the reference makes the access); then the bytes there.
pub trait Mem {
    fn place(&mut self, va: u64, size: u32, write: bool) -> Option<u64>;
    fn load(&mut self, at: u64, size: u32) -> u64;
    fn store(&mut self, at: u64, size: u32, v: u64);
}

fn sx(v: u64, bits: u32) -> i64 {
    ((v as i64) << (64 - bits)) >> (64 - bits)
}

/// Decode instruction `i` (a target relative to the PC is kept as the offset: the same block may run at another
/// address).
pub fn decode(i: u32) -> Op {
    let mut o = Op {
        sf: bit(i, 31) != 0,
        rd: bits(i, 4, 0) as u8,
        rn: bits(i, 9, 5) as u8,
        rm: bits(i, 20, 16) as u8,
        ..Op::default()
    };
    let w = if o.sf { 64 } else { 32 };
    o.k = if i & 0x1f80_0000 == 0x1100_0000 {
        o.op = bit(i, 30) as u8;
        o.s = bit(i, 29) != 0;
        o.imm = (bits(i, 21, 10) as u64) << (12 * bit(i, 22));
        K::AddImm
    } else if i & 0x1f20_0000 == 0x0b00_0000 {
        o.op = bit(i, 30) as u8;
        o.s = bit(i, 29) != 0;
        o.sh = bits(i, 23, 22) as u8;
        o.amt = bits(i, 15, 10) as u8;
        if o.sh == 3 || (!o.sf && o.amt >= 32) {
            return Op::default();
        }
        K::AddReg
    } else if i & 0x1f00_0000 == 0x0a00_0000 {
        o.op = bits(i, 30, 29) as u8;
        o.sh = (bits(i, 23, 22) | bit(i, 21) << 7) as u8;
        o.amt = bits(i, 15, 10) as u8;
        if !o.sf && o.amt >= 32 {
            return Op::default();
        }
        K::LogReg
    } else if i & 0x1f80_0000 == 0x1200_0000 {
        if !o.sf && bit(i, 22) != 0 {
            return Op::default();
        }
        let Some((m, _)) =
            crate::sem::decode_bit_masks(bit(i, 22), bits(i, 15, 10), bits(i, 21, 16), true, w)
        else {
            return Op::default();
        };
        o.op = bits(i, 30, 29) as u8;
        o.imm = m;
        K::LogImm
    } else if i & 0x1f80_0000 == 0x1280_0000 {
        let hw = bits(i, 22, 21);
        o.op = bits(i, 30, 29) as u8;
        if o.op == 1 || (!o.sf && hw >= 2) {
            return Op::default();
        }
        o.amt = (16 * hw) as u8;
        o.imm = (bits(i, 20, 5) as u64) << o.amt;
        K::Mov
    } else if i & 0x1f00_0000 == 0x1000_0000 {
        let imm = sx((bits(i, 23, 5) << 2 | bits(i, 30, 29)) as u64, 21);
        o.op = bit(i, 31) as u8;
        o.imm = if o.op == 0 {
            imm as u64
        } else {
            (imm << 12) as u64
        };
        K::Adr
    } else if i & 0x1f80_0000 == 0x1300_0000 {
        let opc = bits(i, 30, 29);
        let n = bit(i, 22);
        if opc == 1 || opc == 3 || n != bit(i, 31) {
            return Op::default();
        }
        let (immr, imms) = (bits(i, 21, 16), bits(i, 15, 10));
        if !o.sf && (immr >= 32 || imms >= 32) {
            return Op::default();
        }
        let Some((wm, tm)) = crate::sem::decode_bit_masks(n, imms, immr, false, w) else {
            return Op::default();
        };
        o.op = (opc == 0) as u8;
        o.amt = immr as u8;
        o.r2 = imms as u8;
        o.imm = wm;
        o.imm2 = tm;
        K::Bfm
    } else if i & 0x1fe0_0000 == 0x1a80_0000 && bit(i, 29) == 0 && bit(i, 11) == 0 {
        o.op = (bit(i, 30) << 1 | bit(i, 10)) as u8;
        o.r2 = bits(i, 15, 12) as u8;
        K::Csel
    } else if i & 0x3f00_0000 == 0x3900_0000 || i & 0x3f20_0000 == 0x3800_0000 {
        // LDR / STR (unsigned immediate; unscaled, pre- and post-index); not the SIMD registers' (bit 26)
        let size = bits(i, 31, 30);
        let opc = bits(i, 23, 22);
        let (load, ext) = match (size, opc) {
            (_, 0) => (false, 0),
            (_, 1) => (true, 0),
            (0..=2, 2) => (true, 1),
            (0 | 1, 3) => (true, 2),
            // (PRFM, and the reserved encodings)
            _ => return Op::default(),
        };
        if size == 2 && ext == 2 {
            return Op::default();
        }
        o.s = load;
        o.ext = ext;
        o.amt = 1 << size;
        if bit(i, 24) != 0 {
            o.imm = (bits(i, 21, 10) as u64) << size;
            o.wb = 0;
        } else {
            o.imm = sx(bits(i, 20, 12) as u64, 9) as u64;
            o.wb = match bits(i, 11, 10) {
                0b00 => 0,
                0b01 => 1,
                0b11 => 2,
                // (the unprivileged forms)
                _ => return Op::default(),
            };
        }
        // (a base written back that is also the register loaded or stored: the reference decides)
        if o.wb != 0 && o.rn == o.rd && o.rn != 31 {
            return Op::default();
        }
        K::Mem
    } else if (i >> 25) & 0x1f == 0b10100 && bit(i, 26) == 0 {
        let opc = bits(i, 31, 30);
        let load = bit(i, 22) != 0;
        let (size, ext) = match (opc, load) {
            (0, _) => (4, 0),
            (1, true) => (4, 1),
            (2, _) => (8, 0),
            _ => return Op::default(),
        };
        let mode = bits(i, 25, 23);
        o.wb = match mode {
            0b000 | 0b010 => 0,
            0b001 => 1,
            0b011 => 2,
            _ => return Op::default(),
        };
        if opc == 1 && mode == 0 {
            return Op::default();
        }
        o.s = load;
        o.ext = ext;
        o.amt = size;
        o.imm = (sx(bits(i, 21, 15) as u64, 7) * size as i64) as u64;
        o.r2 = bits(i, 14, 10) as u8;
        if load && o.rd == o.r2 {
            return Op::default();
        }
        if o.wb != 0 && o.rn != 31 && (o.rn == o.rd || o.rn == o.r2) {
            return Op::default();
        }
        K::Pair
    } else if i & 0x7c00_0000 == 0x1400_0000 {
        o.op = bit(i, 31) as u8;
        o.imm = (sx(bits(i, 25, 0) as u64, 26) << 2) as u64;
        K::B
    } else if i & 0xff00_0010 == 0x5400_0000 {
        o.op = 0;
        o.r2 = bits(i, 3, 0) as u8;
        o.imm = (sx(bits(i, 23, 5) as u64, 19) << 2) as u64;
        K::CondB
    } else if i & 0x7e00_0000 == 0x3400_0000 {
        o.op = 1 + bit(i, 24) as u8;
        o.imm = (sx(bits(i, 23, 5) as u64, 19) << 2) as u64;
        K::CondB
    } else if i & 0x7e00_0000 == 0x3600_0000 {
        o.op = 3 + bit(i, 24) as u8;
        o.r2 = (bit(i, 31) << 5 | bits(i, 23, 19)) as u8;
        o.imm = (sx(bits(i, 18, 5) as u64, 14) << 2) as u64;
        K::CondB
    } else if matches!(i & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000) {
        o.op = (i >> 21 & 3) as u8;
        K::BrReg
    } else {
        K::Ref
    };
    o
}

/// Register `r` as an operand: X31 reads as zero.
fn xz(st: &ArchState, r: u8) -> u64 {
    if r == 31 { 0 } else { st.x[r as usize] }
}
/// Register `r` as an operand, 31: the stack pointer.
fn xsp(st: &ArchState, r: u8) -> u64 {
    if r == 31 { st.sp() } else { st.x[r as usize] }
}
fn set_xz(st: &mut ArchState, r: u8, v: u64) {
    if r != 31 {
        st.x[r as usize] = v;
    }
}
fn set_xsp(st: &mut ArchState, r: u8, v: u64) {
    if r == 31 {
        st.set_sp(v)
    } else {
        st.x[r as usize] = v
    }
}

fn shifted(v: u64, sh: u8, amt: u8, sf: bool) -> u64 {
    let (m, w) = if sf {
        (u64::MAX, 64)
    } else {
        (0xffff_ffff, 32)
    };
    let v = v & m;
    let a = amt as u32;
    (match sh & 3 {
        0 => v << a,
        1 => v >> a,
        2 => {
            if sf {
                ((v as i64) >> a) as u64
            } else {
                ((v as u32 as i32) >> a) as u32 as u64
            }
        }
        _ => {
            if a == 0 {
                v
            } else {
                (v >> a) | (v << (w - a))
            }
        }
    }) & m
}

fn logic_nzcv(r: u64, sf: bool) -> u32 {
    let (n, z) = if sf {
        (r >> 63 != 0, r == 0)
    } else {
        (r >> 31 & 1 != 0, r as u32 == 0)
    };
    (n as u32) << 31 | (z as u32) << 30
}

/// What became of a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    /// done; the PC is the next instruction's or the branch's target
    Done,
    /// nothing was done: the reference runs it
    Ref,
}

/// Run `o` (decoded at the PC) on `st`. (Not inlined: the stage's time stays visible in a profile, as x86-64's
/// `run_ops`.)
#[inline(never)]
pub fn run(o: &Op, st: &mut ArchState, mem: &mut dyn Mem) -> Out {
    let next = st.pc.wrapping_add(4);
    let wd = if o.sf { W::W64 } else { W::W32 };
    let m = wd.mask();
    match o.k {
        K::Ref => return Out::Ref,
        K::AddImm | K::AddReg => {
            let a = if o.k == K::AddImm {
                xsp(st, o.rn)
            } else {
                xz(st, o.rn)
            } & m;
            let b = if o.k == K::AddImm {
                o.imm
            } else {
                shifted(xz(st, o.rm), o.sh, o.amt, o.sf)
            } & m;
            let r = if o.s {
                let (r, f) = if o.op == 0 {
                    add_with_flags(wd, a, b, 0)
                } else {
                    add_with_flags(wd, a, !b & m, 1)
                };
                st.pstate.nzcv = f;
                r & m
            } else if o.op == 0 {
                a.wrapping_add(b) & m
            } else {
                a.wrapping_sub(b) & m
            };
            if o.k == K::AddImm && !o.s {
                set_xsp(st, o.rd, r);
            } else {
                set_xz(st, o.rd, r);
            }
        }
        K::LogReg | K::LogImm => {
            let a = xz(st, o.rn) & m;
            let mut b = if o.k == K::LogImm {
                o.imm
            } else {
                shifted(xz(st, o.rm), o.sh & 3, o.amt, o.sf)
            };
            if o.k == K::LogReg && o.sh & 0x80 != 0 {
                b = !b & m;
            }
            let r = match o.op {
                0 | 3 => a & b,
                1 => a | b,
                _ => a ^ b,
            } & m;
            if o.op == 3 {
                st.pstate.nzcv = logic_nzcv(r, o.sf);
            }
            if o.k == K::LogImm && o.op != 3 {
                set_xsp(st, o.rd, r);
            } else {
                set_xz(st, o.rd, r);
            }
        }
        K::Mov => {
            let r = match o.op {
                0 => !o.imm & m,
                2 => o.imm,
                _ => (xz(st, o.rd) & !(0xffffu64 << o.amt) | o.imm) & m,
            };
            set_xz(st, o.rd, r);
        }
        K::Adr => {
            let from = if o.op == 0 { st.pc } else { st.pc & !0xfff };
            set_xz(st, o.rd, from.wrapping_add(o.imm));
        }
        K::Bfm => {
            let src = xz(st, o.rn) & m;
            let w = if o.sf { 64 } else { 32 };
            let r = o.amt as u32;
            let ror = if r == 0 {
                src
            } else {
                ((src >> r) | (src << (w - r))) & m
            };
            let bot = ror & o.imm;
            let top = if o.op != 0 && src >> o.r2 & 1 != 0 {
                m
            } else {
                0
            };
            set_xz(st, o.rd, (top & !o.imm2 | bot & o.imm2) & m);
        }
        K::Csel => {
            let r = if cond_holds(o.r2 as u32, st.pstate.nzcv) {
                xz(st, o.rn)
            } else {
                let b = xz(st, o.rm);
                match o.op {
                    0 => b,
                    1 => b.wrapping_add(1),
                    2 => !b,
                    _ => b.wrapping_neg(),
                }
            } & m;
            set_xz(st, o.rd, r);
        }
        K::Mem | K::Pair => {
            let size = o.amt as u32;
            let base = if o.rn == 31 {
                // (SCTLR_EL1.SA, SA0: a misaligned stack pointer faults)
                let check = if st.pstate.el == 0 { 1 << 4 } else { 1 << 3 };
                let sp = st.sp();
                if st.sys.sctlr_el1 & check != 0 && sp & 15 != 0 {
                    return Out::Ref;
                }
                sp
            } else {
                st.x[o.rn as usize]
            };
            // (SCTLR_EL1.A: every access is checked for alignment, the reference's)
            if st.sys.sctlr_el1 & 2 != 0 {
                return Out::Ref;
            }
            let shifted_base = base.wrapping_add(o.imm);
            let addr = if o.wb == 1 { base } else { shifted_base };
            let n = if o.k == K::Pair { 2 } else { 1 };
            let regs = [o.rd, o.r2];
            let mut at = [0u64; 2];
            for (k, a) in at.iter_mut().enumerate().take(n) {
                let va = addr.wrapping_add(k as u64 * size as u64);
                let Some(p) = mem.place(va, size, !o.s) else {
                    return Out::Ref;
                };
                *a = p;
            }
            if o.s {
                let mut v = [0u64; 2];
                for k in 0..n {
                    let x = mem.load(at[k], size);
                    v[k] = match o.ext {
                        0 => x,
                        1 => sx(x, 8 * size) as u64,
                        _ => sx(x, 8 * size) as u64 & 0xffff_ffff,
                    };
                }
                for k in 0..n {
                    set_xz(st, regs[k], v[k]);
                }
            } else {
                let v = [xz(st, regs[0]), xz(st, regs[1])];
                for k in 0..n {
                    mem.store(at[k], size, v[k]);
                }
            }
            if o.wb != 0 {
                set_xsp(st, o.rn, shifted_base);
            }
        }
        K::B => {
            if o.op != 0 {
                st.x[30] = next;
            }
            st.pc = crate::step::branch_addr(st, st.pc.wrapping_add(o.imm));
            return Out::Done;
        }
        K::CondB => {
            let taken = match o.op {
                0 => cond_holds(o.r2 as u32, st.pstate.nzcv),
                1 | 2 => {
                    let v = xz(st, o.rd) & if o.sf { u64::MAX } else { 0xffff_ffff };
                    (v == 0) == (o.op == 1)
                }
                _ => (xz(st, o.rd) >> o.r2 & 1 == 0) == (o.op == 3),
            };
            st.pc = if taken {
                crate::step::branch_addr(st, st.pc.wrapping_add(o.imm))
            } else {
                next
            };
            return Out::Done;
        }
        K::BrReg => {
            let t = xz(st, o.rn);
            if o.op == 1 {
                st.x[30] = next;
            }
            st.pc = crate::step::branch_addr(st, t);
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

    struct Bits(u64);
    impl Bits {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    const BASE: u64 = 0x1_0000;
    const BYTES: usize = 0x2_0000;

    /// The flat memory as a form reaches it.
    struct Flat<'a>(&'a mut Vec<u8>);
    impl Mem for Flat<'_> {
        fn place(&mut self, va: u64, size: u32, _write: bool) -> Option<u64> {
            let off = va.checked_sub(BASE)?;
            (off + size as u64 <= self.0.len() as u64).then_some(off)
        }
        fn load(&mut self, at: u64, size: u32) -> u64 {
            let mut b = [0u8; 8];
            b[..size as usize].copy_from_slice(&self.0[at as usize..at as usize + size as usize]);
            u64::from_le_bytes(b)
        }
        fn store(&mut self, at: u64, size: u32, v: u64) {
            self.0[at as usize..at as usize + size as usize]
                .copy_from_slice(&v.to_le_bytes()[..size as usize]);
        }
    }

    /// Words of the forms here, at random, and some others.
    fn word(b: &mut Bits) -> u32 {
        let r = b.next() as u32;
        let fixed: [(u32, u32); 15] = [
            (0x1f80_0000, 0x1100_0000),
            (0x1f20_0000, 0x0b00_0000),
            (0x1f00_0000, 0x0a00_0000),
            (0x1f80_0000, 0x1200_0000),
            (0x1f80_0000, 0x1280_0000),
            (0x1f00_0000, 0x1000_0000),
            (0x1f80_0000, 0x1300_0000),
            (0x1fe0_0000, 0x1a80_0000),
            (0x3f00_0000, 0x3900_0000),
            (0x3f20_0000, 0x3800_0000),
            (0x3e00_0000, 0x2800_0000),
            (0x7c00_0000, 0x1400_0000),
            (0xff00_0010, 0x5400_0000),
            (0x7c00_0000, 0x3400_0000),
            (0xff9f_fc1f, 0xd61f_0000),
        ];
        let (mask, val) = fixed[(b.next() % fixed.len() as u64) as usize];
        (r & !mask) | val
    }

    #[test]
    fn every_form_gives_what_the_reference_gives() {
        let mut b = Bits(0x1234_5678_9abc_def1);
        let (mut ran, mut forms) = (0usize, std::collections::BTreeSet::new());
        for _ in 0..300_000 {
            let i = word(&mut b);
            let pc = BASE + 0x8000 + 4 * (b.next() % 0x100);
            let o = decode(i);
            if o.k == K::Ref {
                continue;
            }
            let mut st = ArchState::default();
            st.sys.vbar_el1 = 0xdead_0000;
            st.pstate.el = if b.next() & 1 == 0 { 0 } else { 1 };
            st.pstate.nzcv = (b.next() as u32) & 0xf000_0000;
            // registers: addresses inside the memory (aligned to 16), small numbers, or random bits
            for x in st.x.iter_mut() {
                *x = match b.next() % 3 {
                    0 => BASE + 0x8000 + (b.next() % 0x1000) * 16,
                    1 => b.next() % 64,
                    _ => b.next(),
                };
            }
            st.set_sp(BASE + 0x8000 + (b.next() % 0x1000) * 16);
            st.pc = pc;
            let mut bytes = vec![0u8; BYTES];
            for x in bytes.iter_mut() {
                *x = b.next() as u8;
            }
            let mut fast_st = st.clone();
            let mut fast_mem = bytes.clone();
            let out = run(&o, &mut fast_st, &mut Flat(&mut fast_mem));
            if out == Out::Ref {
                continue;
            }
            let mut mem = FlatMem {
                base: BASE,
                bytes,
                platform: NoPlatform,
            };
            let mut fx = Vec::new();
            let step = crate::step::execute(&mut st, &mut mem, i, &mut fx);
            // (the reference raised an exception, as a misaligned device access with the MMU off: not compared)
            if !matches!(step, crate::step::Step::Done) || st.pc & !0xfff == 0xdead_0000 {
                continue;
            }
            ran += 1;
            forms.insert(o.k as u8);
            assert_eq!(fast_st.x, st.x, "{i:#010x} at {pc:#x}: registers");
            assert_eq!(fast_st.sp(), st.sp(), "{i:#010x}: SP");
            assert_eq!(fast_st.pc, st.pc, "{i:#010x}: PC");
            assert_eq!(fast_st.pstate.nzcv, st.pstate.nzcv, "{i:#010x}: NZCV");
            assert!(fast_mem == mem.bytes, "{i:#010x}: memory");
        }
        eprintln!("{ran} words of {} kinds", forms.len());
        assert!(ran > 10_000);
    }
}
