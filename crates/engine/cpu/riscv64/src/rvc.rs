//! The compressed instructions (C, with Zcb and Zcmop) as the 32-bit instructions they stand for. Each 16-bit
//! instruction of RV64 has a 32-bit equivalent (the unprivileged specification's tables), apart from the length,
//! which decides where execution goes on and what a link register gets: the meaning (`crate::sem`) is written once,
//! for the 32-bit forms, and told the length.

/// The length in bytes of the instruction whose first 16 bits are `lo`: 2 (compressed) or 4. (Longer encodings are
/// reserved; they are taken as 4-byte instructions, which decode as undefined.)
pub fn length(lo: u16) -> u32 {
    if lo & 3 != 3 { 2 } else { 4 }
}

fn bit(c: u32, n: u32) -> u32 {
    (c >> n) & 1
}

fn bits(c: u32, hi: u32, lo: u32) -> u32 {
    (c >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// A compressed register field (3 bits): x8..x15.
fn creg(f: u32) -> u32 {
    8 + f
}

fn i_type(op: u32, rd: u32, f3: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xfff) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}

fn s_type(op: u32, f3: u32, rs1: u32, rs2: u32, imm: i32) -> u32 {
    let imm = imm as u32;
    (bits(imm, 11, 5) << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (bits(imm, 4, 0) << 7) | op
}

fn r_type(op: u32, rd: u32, f3: u32, rs1: u32, rs2: u32, f7: u32) -> u32 {
    (f7 << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}

fn b_type(f3: u32, rs1: u32, rs2: u32, imm: i32) -> u32 {
    let imm = imm as u32;
    (bit(imm, 12) << 31)
        | (bits(imm, 10, 5) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (f3 << 12)
        | (bits(imm, 4, 1) << 8)
        | (bit(imm, 11) << 7)
        | 0x63
}

fn j_type(rd: u32, imm: i32) -> u32 {
    let imm = imm as u32;
    (bit(imm, 20) << 31)
        | (bits(imm, 10, 1) << 21)
        | (bit(imm, 11) << 20)
        | (bits(imm, 19, 12) << 12)
        | (rd << 7)
        | 0x6f
}

/// Sign-extend the low `n` bits.
fn sx(v: u32, n: u32) -> i32 {
    ((v << (32 - n)) as i32) >> (32 - n)
}

const LOAD: u32 = 0x03;
const LOAD_FP: u32 = 0x07;
const OP_IMM: u32 = 0x13;
const OP_IMM_32: u32 = 0x1b;
const STORE: u32 = 0x23;
const STORE_FP: u32 = 0x27;
const OP: u32 = 0x33;
const OP_32: u32 = 0x3b;
const LUI: u32 = 0x37;
const JALR: u32 = 0x67;
/// ADDI x0, x0, 0
const NOP: u32 = 0x13;

/// The 32-bit instruction the compressed instruction `c` stands for; `None` for a reserved or illegal one.
pub fn expand(c: u16) -> Option<u32> {
    let c = c as u32;
    let f3 = bits(c, 15, 13);
    let rd = bits(c, 11, 7);
    let rs2 = bits(c, 6, 2);
    let rdp = creg(bits(c, 4, 2));
    let rs1p = creg(bits(c, 9, 7));
    // the 6-bit immediate of C.ADDI, C.LI, C.ANDI, ...
    let imm6 = sx((bit(c, 12) << 5) | bits(c, 6, 2), 6);
    Some(match (c & 3, f3) {
        (0, 0) => {
            // C.ADDI4SPN (all zeros: illegal)
            let imm = (bits(c, 12, 11) << 4)
                | (bits(c, 10, 7) << 6)
                | (bit(c, 6) << 2)
                | (bit(c, 5) << 3);
            if imm == 0 {
                return None;
            }
            i_type(OP_IMM, rdp, 0, 2, imm as i32)
        }
        (0, 1) => {
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 6, 5) << 6);
            i_type(LOAD_FP, rdp, 3, rs1p, imm as i32)
        }
        (0, 2) => {
            let imm = (bits(c, 12, 10) << 3) | (bit(c, 6) << 2) | (bit(c, 5) << 6);
            i_type(LOAD, rdp, 2, rs1p, imm as i32)
        }
        (0, 3) => {
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 6, 5) << 6);
            i_type(LOAD, rdp, 3, rs1p, imm as i32)
        }
        (0, 4) => {
            // Zcb: C.LBU, C.LHU, C.LH, C.SB, C.SH
            let (u0, u1) = (bit(c, 6), bit(c, 5));
            match bits(c, 12, 10) {
                0 => i_type(LOAD, rdp, 4, rs1p, ((u1 << 1) | u0) as i32),
                1 if u0 == 0 => i_type(LOAD, rdp, 5, rs1p, (u1 << 1) as i32),
                1 => i_type(LOAD, rdp, 1, rs1p, (u1 << 1) as i32),
                2 => s_type(STORE, 0, rs1p, rdp, ((u1 << 1) | u0) as i32),
                3 if u0 == 0 => s_type(STORE, 1, rs1p, rdp, (u1 << 1) as i32),
                _ => return None,
            }
        }
        (0, 5) => {
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 6, 5) << 6);
            s_type(STORE_FP, 3, rs1p, rdp, imm as i32)
        }
        (0, 6) => {
            let imm = (bits(c, 12, 10) << 3) | (bit(c, 6) << 2) | (bit(c, 5) << 6);
            s_type(STORE, 2, rs1p, rdp, imm as i32)
        }
        (0, 7) => {
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 6, 5) << 6);
            s_type(STORE, 3, rs1p, rdp, imm as i32)
        }
        // C.ADDI, C.NOP (and their hints)
        (1, 0) => i_type(OP_IMM, rd, 0, rd, imm6),
        (1, 1) => {
            // C.ADDIW
            if rd == 0 {
                return None;
            }
            i_type(OP_IMM_32, rd, 0, rd, imm6)
        }
        // C.LI
        (1, 2) => i_type(OP_IMM, rd, 0, 0, imm6),
        (1, 3) => {
            if rd == 2 {
                // C.ADDI16SP
                let imm = (bit(c, 12) << 9)
                    | (bit(c, 6) << 4)
                    | (bit(c, 5) << 6)
                    | (bits(c, 4, 3) << 7)
                    | (bit(c, 2) << 5);
                if imm == 0 {
                    return None;
                }
                i_type(OP_IMM, 2, 0, 2, sx(imm, 10))
            } else {
                let imm = (bit(c, 12) << 17) | (bits(c, 6, 2) << 12);
                if imm == 0 {
                    // Zcmop: C.MOP.n (an odd register of x1..x15) does nothing
                    if bit(c, 12) == 0 && rd & 1 == 1 && rd < 16 {
                        return Some(NOP);
                    }
                    return None;
                }
                // C.LUI
                ((sx(imm, 18) as u32) & 0xffff_f000) | (rd << 7) | LUI
            }
        }
        (1, 4) => {
            let shamt = (bit(c, 12) << 5) | bits(c, 6, 2);
            match bits(c, 11, 10) {
                // C.SRLI, C.SRAI
                0 => i_type(OP_IMM, rs1p, 5, rs1p, shamt as i32),
                1 => i_type(OP_IMM, rs1p, 5, rs1p, (shamt | 0x400) as i32),
                // C.ANDI
                2 => i_type(OP_IMM, rs1p, 7, rs1p, imm6),
                _ => {
                    let r2 = rdp;
                    match (bit(c, 12), bits(c, 6, 5)) {
                        (0, 0) => r_type(OP, rs1p, 0, rs1p, r2, 0x20),
                        (0, 1) => r_type(OP, rs1p, 4, rs1p, r2, 0),
                        (0, 2) => r_type(OP, rs1p, 6, rs1p, r2, 0),
                        (0, 3) => r_type(OP, rs1p, 7, rs1p, r2, 0),
                        (1, 0) => r_type(OP_32, rs1p, 0, rs1p, r2, 0x20),
                        (1, 1) => r_type(OP_32, rs1p, 0, rs1p, r2, 0),
                        // Zcb: C.MUL
                        (1, 2) => r_type(OP, rs1p, 0, rs1p, r2, 1),
                        _ => match bits(c, 4, 2) {
                            // C.ZEXT.B: ANDI rd, rd, 255
                            0 => i_type(OP_IMM, rs1p, 7, rs1p, 0xff),
                            // C.SEXT.B, C.SEXT.H (Zbb)
                            1 => i_type(OP_IMM, rs1p, 1, rs1p, 0x604),
                            // C.ZEXT.H (Zbb): ZEXT.H
                            2 => r_type(OP_32, rs1p, 4, rs1p, 0, 0x04),
                            3 => i_type(OP_IMM, rs1p, 1, rs1p, 0x605),
                            // C.ZEXT.W (Zba): ADD.UW rd, rd, x0
                            4 => r_type(OP_32, rs1p, 0, rs1p, 0, 0x04),
                            // C.NOT: XORI rd, rd, -1
                            5 => i_type(OP_IMM, rs1p, 4, rs1p, -1),
                            _ => return None,
                        },
                    }
                }
            }
        }
        (1, 5) => {
            // C.J
            let imm = (bit(c, 12) << 11)
                | (bit(c, 11) << 4)
                | (bits(c, 10, 9) << 8)
                | (bit(c, 8) << 10)
                | (bit(c, 7) << 6)
                | (bit(c, 6) << 7)
                | (bits(c, 5, 3) << 1)
                | (bit(c, 2) << 5);
            j_type(0, sx(imm, 12))
        }
        (1, 6) | (1, 7) => {
            // C.BEQZ, C.BNEZ
            let imm = (bit(c, 12) << 8)
                | (bits(c, 11, 10) << 3)
                | (bits(c, 6, 5) << 6)
                | (bits(c, 4, 3) << 1)
                | (bit(c, 2) << 5);
            b_type(f3 & 1, rs1p, 0, sx(imm, 9))
        }
        (2, 0) => {
            // C.SLLI
            let shamt = (bit(c, 12) << 5) | bits(c, 6, 2);
            i_type(OP_IMM, rd, 1, rd, shamt as i32)
        }
        (2, 1) => {
            // C.FLDSP
            let imm = (bit(c, 12) << 5) | (bits(c, 6, 5) << 3) | (bits(c, 4, 2) << 6);
            i_type(LOAD_FP, rd, 3, 2, imm as i32)
        }
        (2, 2) => {
            // C.LWSP
            if rd == 0 {
                return None;
            }
            let imm = (bit(c, 12) << 5) | (bits(c, 6, 4) << 2) | (bits(c, 3, 2) << 6);
            i_type(LOAD, rd, 2, 2, imm as i32)
        }
        (2, 3) => {
            // C.LDSP
            if rd == 0 {
                return None;
            }
            let imm = (bit(c, 12) << 5) | (bits(c, 6, 5) << 3) | (bits(c, 4, 2) << 6);
            i_type(LOAD, rd, 3, 2, imm as i32)
        }
        (2, 4) => match (bit(c, 12), rd, rs2) {
            // C.JR
            (0, 0, 0) => return None,
            (0, _, 0) => i_type(JALR, 0, 0, rd, 0),
            // C.MV
            (0, _, _) => r_type(OP, rd, 0, 0, rs2, 0),
            // C.EBREAK
            (1, 0, 0) => 0x0010_0073,
            // C.JALR
            (1, _, 0) => i_type(JALR, 1, 0, rd, 0),
            // C.ADD
            _ => r_type(OP, rd, 0, rd, rs2, 0),
        },
        (2, 5) => {
            // C.FSDSP
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 9, 7) << 6);
            s_type(STORE_FP, 3, 2, rs2, imm as i32)
        }
        (2, 6) => {
            // C.SWSP
            let imm = (bits(c, 12, 9) << 2) | (bits(c, 8, 7) << 6);
            s_type(STORE, 2, 2, rs2, imm as i32)
        }
        (2, 7) => {
            // C.SDSP
            let imm = (bits(c, 12, 10) << 3) | (bits(c, 9, 7) << 6);
            s_type(STORE, 3, 2, rs2, imm as i32)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansions_known_from_the_assembler() {
        // (pairs from `llvm-mc -triple=riscv64 -mattr=+c,+zcb -show-encoding`)
        // c.addi4spn a0, sp, 16 -> addi a0, sp, 16
        assert_eq!(expand(0x0808), Some(0x0101_0513));
        // c.lw a1, 4(a0) -> lw a1, 4(a0)
        assert_eq!(expand(0x414c), Some(0x0045_2583));
        // c.ld a1, 8(a0) -> ld a1, 8(a0)
        assert_eq!(expand(0x650c), Some(0x0085_3583));
        // c.sd a1, 8(a0) -> sd a1, 8(a0)
        assert_eq!(expand(0xe50c), Some(0x00b5_3423));
        // c.addi a0, -1 -> addi a0, a0, -1
        assert_eq!(expand(0x157d), Some(0xfff5_0513));
        // c.li a0, 5 -> addi a0, zero, 5
        assert_eq!(expand(0x4515), Some(0x0050_0513));
        // c.lui a0, 1 -> lui a0, 1
        assert_eq!(expand(0x6505), Some(0x0000_1537));
        // c.addi16sp sp, -32 -> addi sp, sp, -32
        assert_eq!(expand(0x1101), Some(0xfe01_0113));
        // c.srli a0, 3 -> srli a0, a0, 3
        assert_eq!(expand(0x810d), Some(0x0035_5513));
        // c.srai a0, 3 -> srai a0, a0, 3
        assert_eq!(expand(0x850d), Some(0x4035_5513));
        // c.sub a0, a1 -> sub a0, a0, a1
        assert_eq!(expand(0x8d0d), Some(0x40b5_0533));
        // c.addw a0, a1 -> addw a0, a0, a1
        assert_eq!(expand(0x9d2d), Some(0x00b5_053b));
        // c.j .+0 -> jal zero, 0
        assert_eq!(expand(0xa001), Some(0x0000_006f));
        // c.beqz a0, .+8 -> beq a0, zero, 8
        assert_eq!(expand(0xc501), Some(0x0005_0463));
        // c.slli a0, 2 -> slli a0, a0, 2
        assert_eq!(expand(0x050a), Some(0x0025_1513));
        // c.ldsp ra, 8(sp) -> ld ra, 8(sp)
        assert_eq!(expand(0x60a2), Some(0x0081_3083));
        // c.sdsp ra, 8(sp) -> sd ra, 8(sp)
        assert_eq!(expand(0xe406), Some(0x0011_3423));
        // c.jr ra -> jalr zero, 0(ra); c.jalr a0 -> jalr ra, 0(a0)
        assert_eq!(expand(0x8082), Some(0x0000_8067));
        assert_eq!(expand(0x9502), Some(0x0005_00e7));
        // c.mv a0, a1 -> add a0, zero, a1; c.add a0, a1 -> add a0, a0, a1
        assert_eq!(expand(0x852e), Some(0x00b0_0533));
        assert_eq!(expand(0x952e), Some(0x00b5_0533));
        // c.ebreak
        assert_eq!(expand(0x9002), Some(0x0010_0073));
        // Zcb: c.lbu a1, 1(a0) -> lbu a1, 1(a0); c.mul a0, a1 -> mul a0, a0, a1; c.not a0 -> xori a0, a0, -1
        assert_eq!(expand(0x814c), Some(0x0015_4583));
        assert_eq!(expand(0x9d4d), Some(0x02b5_0533));
        assert_eq!(expand(0x9d75), Some(0xfff5_4513));
        // the zero word and c.addi4spn with a zero immediate are illegal; c.lwsp with rd zero is reserved
        assert_eq!(expand(0), None);
        assert_eq!(expand(0x4002), None);
        assert_eq!(length(0x0001), 2);
        assert_eq!(length(0x0013), 4);
    }
}
