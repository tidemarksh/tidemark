//! The meaning of the integer instructions (RV64I, M, A, Zba, Zbb, Zbs, Zbc, Zicond, Zacas, Zabha, Zicbom, Zicboz,
//! the hints of Zicbop, Zihintpause and Zihintntl), written once against [`Ops`]: the reference executes it, the
//! probe records it, the translating engine emits wasm from it.
//!
//! A compressed instruction is given as the 32-bit instruction it stands for (`crate::rvc::expand`), with its length.
//! System instructions, floating point and vectors are [`Flow::Other`]: `crate::step` runs them.

use crate::ops::{Amo, Bin, Cmp, Fence, Flow, Ops, Un, W};

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Sign-extend the low `n` bits.
fn sx(v: u32, n: u32) -> i64 {
    (((v as u64) << (64 - n)) as i64) >> (64 - n)
}

pub fn imm_i(i: u32) -> i64 {
    sx(i >> 20, 12)
}

pub fn imm_s(i: u32) -> i64 {
    sx((bits(i, 31, 25) << 5) | bits(i, 11, 7), 12)
}

pub fn imm_b(i: u32) -> i64 {
    sx(
        (bits(i, 31, 31) << 12)
            | (bits(i, 7, 7) << 11)
            | (bits(i, 30, 25) << 5)
            | (bits(i, 11, 8) << 1),
        13,
    )
}

pub fn imm_j(i: u32) -> i64 {
    sx(
        (bits(i, 31, 31) << 20)
            | (bits(i, 19, 12) << 12)
            | (bits(i, 20, 20) << 11)
            | (bits(i, 30, 21) << 1),
        21,
    )
}

pub fn imm_u(i: u32) -> i64 {
    (i & 0xffff_f000) as i32 as i64
}

/// A link register of the calling convention's hints: ra (x1) or t0 (x5).
fn is_link(r: u32) -> bool {
    r == 1 || r == 5
}

/// x[r] (x0 reads as zero).
fn get<O: Ops + ?Sized>(o: &mut O, r: u32) -> O::V {
    if r == 0 { o.c(0) } else { o.x(r) }
}

/// x[r] = v (a write of x0 is dropped).
fn put<O: Ops + ?Sized>(o: &mut O, r: u32, v: O::V) {
    if r != 0 {
        o.set_x(r, v);
    }
}

fn zext32<O: Ops + ?Sized>(o: &mut O, v: O::V) -> O::V {
    let m = o.c(0xffff_ffff);
    o.bin(Bin::And, W::W64, v, m)
}

fn not<O: Ops + ?Sized>(o: &mut O, v: O::V) -> O::V {
    let m = o.c(u64::MAX);
    o.bin(Bin::Xor, W::W64, v, m)
}

/// 1 or 0 as `c` holds.
fn flag<O: Ops + ?Sized>(o: &mut O, c: O::B) -> O::V {
    let (one, zero) = (o.c(1), o.c(0));
    o.select(c, one, zero)
}

/// The single bit `1 << (b mod 64)`.
fn single_bit<O: Ops + ?Sized>(o: &mut O, b: O::V) -> O::V {
    let one = o.c(1);
    o.bin(Bin::Sll, W::W64, one, b)
}

/// The meaning of the instruction `i` (of `len` bytes: 2 for a compressed one, given expanded) at `pc`.
pub fn exec<O: Ops + ?Sized>(o: &mut O, i: u32, len: u32, pc: u64) -> Flow<O::V, O::B> {
    let rd = bits(i, 11, 7);
    let rs1 = bits(i, 19, 15);
    let rs2 = bits(i, 24, 20);
    let f3 = bits(i, 14, 12);
    let f7 = bits(i, 31, 25);
    let next = pc.wrapping_add(len as u64);
    match i & 0x7f {
        // LUI
        0x37 => {
            let v = o.c(imm_u(i) as u64);
            put(o, rd, v);
        }
        // AUIPC
        0x17 => {
            let v = o.code_addr(pc.wrapping_add(imm_u(i) as u64));
            put(o, rd, v);
        }
        // JAL
        0x6f => {
            let t = pc.wrapping_add(imm_j(i) as u64);
            if rd != 0 {
                let link = o.code_addr(next);
                put(o, rd, link);
            }
            return if is_link(rd) {
                Flow::Call(t)
            } else {
                Flow::Branch(t)
            };
        }
        // JALR
        0x67 => {
            if f3 != 0 {
                return Flow::Undefined;
            }
            let base = get(o, rs1);
            let off = o.c(imm_i(i) as u64);
            let sum = o.bin(Bin::Add, W::W64, base, off);
            let m = o.c(!1);
            let t = o.bin(Bin::And, W::W64, sum, m);
            if rd != 0 {
                let link = o.code_addr(next);
                put(o, rd, link);
            }
            return if is_link(rd) {
                Flow::CallInd(t)
            } else if rd == 0 && is_link(rs1) {
                Flow::Ret(t)
            } else {
                Flow::Jump(t)
            };
        }
        // BRANCH
        0x63 => {
            let op = match f3 {
                0 => Cmp::Eq,
                1 => Cmp::Ne,
                4 => Cmp::Lt,
                5 => Cmp::Ge,
                6 => Cmp::LtU,
                7 => Cmp::GeU,
                _ => return Flow::Undefined,
            };
            let a = get(o, rs1);
            let b = get(o, rs2);
            let c = o.cmp(op, a, b);
            return Flow::CondBranch(c, pc.wrapping_add(imm_b(i) as u64));
        }
        // LOAD
        0x03 => {
            let (size, signed) = match f3 {
                0 => (1, true),
                1 => (2, true),
                2 => (4, true),
                3 => (8, false),
                4 => (1, false),
                5 => (2, false),
                6 => (4, false),
                _ => return Flow::Undefined,
            };
            let base = get(o, rs1);
            let off = o.c(imm_i(i) as u64);
            let a = o.bin(Bin::Add, W::W64, base, off);
            let v = o.load(a, size, signed);
            put(o, rd, v);
        }
        // STORE
        0x23 => {
            if f3 > 3 {
                return Flow::Undefined;
            }
            let base = get(o, rs1);
            let off = o.c(imm_s(i) as u64);
            let a = o.bin(Bin::Add, W::W64, base, off);
            let v = get(o, rs2);
            o.store(a, 1 << f3, v);
        }
        // OP-IMM
        0x13 => {
            let a = get(o, rs1);
            let imm = imm_i(i);
            let shamt = bits(i, 25, 20) as u64;
            let f6 = bits(i, 31, 26);
            let v = match f3 {
                0 => {
                    let b = o.c(imm as u64);
                    o.bin(Bin::Add, W::W64, a, b)
                }
                2 => {
                    let b = o.c(imm as u64);
                    let c = o.cmp(Cmp::Lt, a, b);
                    flag(o, c)
                }
                3 => {
                    let b = o.c(imm as u64);
                    let c = o.cmp(Cmp::LtU, a, b);
                    flag(o, c)
                }
                4 => {
                    let b = o.c(imm as u64);
                    o.bin(Bin::Xor, W::W64, a, b)
                }
                6 => {
                    let b = o.c(imm as u64);
                    o.bin(Bin::Or, W::W64, a, b)
                }
                7 => {
                    let b = o.c(imm as u64);
                    o.bin(Bin::And, W::W64, a, b)
                }
                1 => match (f6, bits(i, 31, 20)) {
                    (0b000000, _) => {
                        let b = o.c(shamt);
                        o.bin(Bin::Sll, W::W64, a, b)
                    }
                    (_, 0x600) => o.un(Un::Clz, W::W64, a),
                    (_, 0x601) => o.un(Un::Ctz, W::W64, a),
                    (_, 0x602) => o.un(Un::Cpop, W::W64, a),
                    (_, 0x604) => o.sext(a, 8),
                    (_, 0x605) => o.sext(a, 16),
                    // BSETI, BCLRI, BINVI
                    (0b001010, _) => {
                        let b = o.c(1 << shamt);
                        o.bin(Bin::Or, W::W64, a, b)
                    }
                    (0b010010, _) => {
                        let b = o.c(!(1 << shamt));
                        o.bin(Bin::And, W::W64, a, b)
                    }
                    (0b011010, _) => {
                        let b = o.c(1 << shamt);
                        o.bin(Bin::Xor, W::W64, a, b)
                    }
                    _ => return Flow::Undefined,
                },
                _ => match (f6, bits(i, 31, 20)) {
                    (0b000000, _) => {
                        let b = o.c(shamt);
                        o.bin(Bin::Srl, W::W64, a, b)
                    }
                    (0b010000, _) => {
                        let b = o.c(shamt);
                        o.bin(Bin::Sra, W::W64, a, b)
                    }
                    (0b011000, _) => {
                        let b = o.c(shamt);
                        o.bin(Bin::Ror, W::W64, a, b)
                    }
                    (_, 0x287) => o.un(Un::OrcB, W::W64, a),
                    (_, 0x6b8) => o.un(Un::Rev8, W::W64, a),
                    // BEXTI
                    (0b010010, _) => {
                        let b = o.c(shamt);
                        let s = o.bin(Bin::Srl, W::W64, a, b);
                        let one = o.c(1);
                        o.bin(Bin::And, W::W64, s, one)
                    }
                    _ => return Flow::Undefined,
                },
            };
            put(o, rd, v);
        }
        // OP-IMM-32
        0x1b => {
            let a = get(o, rs1);
            let shamt = bits(i, 24, 20) as u64;
            let v = match (f3, f7) {
                (0, _) => {
                    let b = o.c(imm_i(i) as u64);
                    o.bin(Bin::Add, W::W32, a, b)
                }
                (1, 0) => {
                    let b = o.c(shamt);
                    o.bin(Bin::Sll, W::W32, a, b)
                }
                // SLLI.UW (a 6-bit amount)
                (1, f) if f >> 1 == 0b000010 => {
                    let z = zext32(o, a);
                    let b = o.c(bits(i, 25, 20) as u64);
                    o.bin(Bin::Sll, W::W64, z, b)
                }
                (1, 0b0110000) => match rs2 {
                    0 => o.un(Un::Clz, W::W32, a),
                    1 => o.un(Un::Ctz, W::W32, a),
                    2 => o.un(Un::Cpop, W::W32, a),
                    _ => return Flow::Undefined,
                },
                (5, 0) => {
                    let b = o.c(shamt);
                    o.bin(Bin::Srl, W::W32, a, b)
                }
                (5, 0b0100000) => {
                    let b = o.c(shamt);
                    o.bin(Bin::Sra, W::W32, a, b)
                }
                (5, 0b0110000) => {
                    let b = o.c(shamt);
                    o.bin(Bin::Ror, W::W32, a, b)
                }
                _ => return Flow::Undefined,
            };
            put(o, rd, v);
        }
        // OP
        0x33 => {
            let a = get(o, rs1);
            let b = get(o, rs2);
            let w = W::W64;
            let v = match (f7, f3) {
                (0, 0) => o.bin(Bin::Add, w, a, b),
                (0x20, 0) => o.bin(Bin::Sub, w, a, b),
                (0, 1) => o.bin(Bin::Sll, w, a, b),
                (0, 2) => {
                    let c = o.cmp(Cmp::Lt, a, b);
                    flag(o, c)
                }
                (0, 3) => {
                    let c = o.cmp(Cmp::LtU, a, b);
                    flag(o, c)
                }
                (0, 4) => o.bin(Bin::Xor, w, a, b),
                (0, 5) => o.bin(Bin::Srl, w, a, b),
                (0x20, 5) => o.bin(Bin::Sra, w, a, b),
                (0, 6) => o.bin(Bin::Or, w, a, b),
                (0, 7) => o.bin(Bin::And, w, a, b),
                // M
                (1, f) => {
                    let op = [
                        Bin::Mul,
                        Bin::MulH,
                        Bin::MulHSU,
                        Bin::MulHU,
                        Bin::Div,
                        Bin::DivU,
                        Bin::Rem,
                        Bin::RemU,
                    ][f as usize];
                    o.bin(op, w, a, b)
                }
                // Zbb: ANDN, ORN, XNOR
                (0x20, 7) => {
                    let nb = not(o, b);
                    o.bin(Bin::And, w, a, nb)
                }
                (0x20, 6) => {
                    let nb = not(o, b);
                    o.bin(Bin::Or, w, a, nb)
                }
                (0x20, 4) => {
                    let x = o.bin(Bin::Xor, w, a, b);
                    not(o, x)
                }
                // Zba: SH1ADD, SH2ADD, SH3ADD
                (0x10, 2 | 4 | 6) => {
                    let s = o.c((f3 >> 1) as u64);
                    let sh = o.bin(Bin::Sll, w, a, s);
                    o.bin(Bin::Add, w, sh, b)
                }
                // Zbc: CLMUL, CLMULR, CLMULH; Zbb: MIN, MINU, MAX, MAXU
                (0x05, 1) => o.bin(Bin::ClMul, w, a, b),
                (0x05, 2) => o.bin(Bin::ClMulR, w, a, b),
                (0x05, 3) => o.bin(Bin::ClMulH, w, a, b),
                (0x05, 4..=7) => {
                    let (op, take_a_if) = match f3 {
                        4 => (Cmp::Lt, true),
                        5 => (Cmp::LtU, true),
                        6 => (Cmp::Lt, false),
                        _ => (Cmp::LtU, false),
                    };
                    let c = o.cmp(op, a, b);
                    if take_a_if {
                        o.select(c, a, b)
                    } else {
                        o.select(c, b, a)
                    }
                }
                // Zbb: ROL, ROR
                (0x30, 1) => o.bin(Bin::Rol, w, a, b),
                (0x30, 5) => o.bin(Bin::Ror, w, a, b),
                // Zbs: BSET, BCLR, BINV, BEXT
                (0x14, 1) => {
                    let m = single_bit(o, b);
                    o.bin(Bin::Or, w, a, m)
                }
                (0x24, 1) => {
                    let m = single_bit(o, b);
                    let nm = not(o, m);
                    o.bin(Bin::And, w, a, nm)
                }
                (0x34, 1) => {
                    let m = single_bit(o, b);
                    o.bin(Bin::Xor, w, a, m)
                }
                (0x24, 5) => {
                    let s = o.bin(Bin::Srl, w, a, b);
                    let one = o.c(1);
                    o.bin(Bin::And, w, s, one)
                }
                // Zicond: CZERO.EQZ, CZERO.NEZ
                (0x07, 5) | (0x07, 7) => {
                    let zero = o.c(0);
                    let c = o.cmp(if f3 == 5 { Cmp::Eq } else { Cmp::Ne }, b, zero);
                    o.select(c, zero, a)
                }
                _ => return Flow::Undefined,
            };
            put(o, rd, v);
        }
        // OP-32
        0x3b => {
            let a = get(o, rs1);
            let b = get(o, rs2);
            let w = W::W32;
            let v = match (f7, f3) {
                (0, 0) => o.bin(Bin::Add, w, a, b),
                (0x20, 0) => o.bin(Bin::Sub, w, a, b),
                (0, 1) => o.bin(Bin::Sll, w, a, b),
                (0, 5) => o.bin(Bin::Srl, w, a, b),
                (0x20, 5) => o.bin(Bin::Sra, w, a, b),
                (1, 0) => o.bin(Bin::Mul, w, a, b),
                (1, 4) => o.bin(Bin::Div, w, a, b),
                (1, 5) => o.bin(Bin::DivU, w, a, b),
                (1, 6) => o.bin(Bin::Rem, w, a, b),
                (1, 7) => o.bin(Bin::RemU, w, a, b),
                // Zba: ADD.UW (ZEXT.W with rs2 zero)
                (0x04, 0) => {
                    let z = zext32(o, a);
                    o.bin(Bin::Add, W::W64, z, b)
                }
                // Zbb: ZEXT.H
                (0x04, 4) if rs2 == 0 => {
                    let m = o.c(0xffff);
                    o.bin(Bin::And, W::W64, a, m)
                }
                // Zba: SH1ADD.UW, SH2ADD.UW, SH3ADD.UW
                (0x10, 2 | 4 | 6) => {
                    let z = zext32(o, a);
                    let s = o.c((f3 >> 1) as u64);
                    let sh = o.bin(Bin::Sll, W::W64, z, s);
                    o.bin(Bin::Add, W::W64, sh, b)
                }
                // Zbb: ROLW, RORW
                (0x30, 1) => o.bin(Bin::Rol, w, a, b),
                (0x30, 5) => o.bin(Bin::Ror, w, a, b),
                _ => return Flow::Undefined,
            };
            put(o, rd, v);
        }
        // MISC-MEM
        0x0f => match f3 {
            // FENCE, FENCE.TSO, PAUSE (fm and the sets are not looked at: every fence orders everything)
            0 => o.fence(Fence::Full),
            // FENCE.I: the system's (`crate::sys`)
            1 => return Flow::Other,
            // CBO.INVAL, CBO.CLEAN, CBO.FLUSH, CBO.ZERO
            2 if rd == 0 => {
                let a = get(o, rs1);
                match i >> 20 {
                    0..=2 => o.manage_block(a),
                    4 => o.zero_block(a),
                    _ => return Flow::Undefined,
                }
            }
            _ => return Flow::Undefined,
        },
        // AMO
        0x2f => {
            let f5 = bits(i, 31, 27);
            let size = match f3 {
                0 => 1,
                1 => 2,
                2 => 4,
                3 => 8,
                // AMOCAS.Q: the system's (`crate::sys`), on register pairs
                4 if f5 == 0b00101 => return Flow::Other,
                _ => return Flow::Undefined,
            };
            let aq_rl = bits(i, 26, 25) != 0;
            if aq_rl {
                o.fence(Fence::Full);
            }
            let a = get(o, rs1);
            let v = match f5 {
                // LR, SC: words and doublewords only
                0b00010 if rs2 == 0 && size >= 4 => o.load_reserved(a, size),
                0b00011 if size >= 4 => {
                    let v = get(o, rs2);
                    o.store_conditional(a, size, v)
                }
                0b00101 => {
                    let expected = get(o, rd);
                    let new = get(o, rs2);
                    o.cas(a, size, expected, new)
                }
                _ => {
                    let op = match f5 {
                        0b00001 => Amo::Swap,
                        0b00000 => Amo::Add,
                        0b00100 => Amo::Xor,
                        0b01100 => Amo::And,
                        0b01000 => Amo::Or,
                        0b10000 => Amo::Min,
                        0b10100 => Amo::Max,
                        0b11000 => Amo::MinU,
                        0b11100 => Amo::MaxU,
                        _ => return Flow::Undefined,
                    };
                    let v = get(o, rs2);
                    o.amo(op, a, size, v)
                }
            };
            put(o, rd, v);
            if aq_rl {
                o.fence(Fence::Full);
            }
        }
        // SYSTEM, LOAD-FP, STORE-FP, the fused multiply-adds, OP-FP, OP-V
        0x73 | 0x07 | 0x27 | 0x43 | 0x47 | 0x4b | 0x4f | 0x53 | 0x57 => return Flow::Other,
        _ => return Flow::Undefined,
    }
    Flow::Next
}
