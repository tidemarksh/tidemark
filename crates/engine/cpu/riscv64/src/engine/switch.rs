//! The targets of a `switch`'s jump table behind a RISC-V indirect jump (as AArch64's `switch` finds them for its
//! shapes), so that the targets are entries of the unit and the jump stays inside it (through the unit's table of
//! entries) instead of leaving for the dispatcher each time. The shapes GCC and LLVM give:
//!
//! ```text
//! li    tN, n ; bltu tN, xI, default        (n + 1 entries; or bgeu xI, tN: n)
//! auipc xT, %pcrel_hi(table) ; addi xT, xT, %pcrel_lo   (or lui + addi)
//! slli  xS, xI, 2 (or 3)
//! add   xS, xS, xT                          (or sh2add xS, xI, xT)
//! lw    xE, 0(xS)                           (a 32-bit offset from the table; ld: an address)
//! add   xE, xE, xT
//! jr    xE
//! ```
//!
//! Each entry is read from guest memory when the unit is translated (the page is taken with the translation). A
//! target that is not really one costs a block that is never run; a target that is missed is learned when it is
//! jumped to. Without the guard nothing is recovered.

use std::collections::BTreeMap;

use super::decode;

/// The most entries read.
const MOST: u64 = 1024;
/// The most instructions looked at before the jump.
const WINDOW: usize = 16;

/// What the instructions before the jump give a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Const(u64),
    /// the index register shifted
    Scaled {
        index: u32,
        shift: u32,
    },
    /// the address of an entry: table + (index << shift)
    Elem {
        table: u64,
        index: u32,
        shift: u32,
    },
    /// an entry of `bytes` bytes loaded from such an address
    Entry {
        table: u64,
        index: u32,
        shift: u32,
        bytes: u32,
    },
    /// an entry plus a base address
    Rel {
        table: u64,
        index: u32,
        shift: u32,
        base: u64,
    },
}

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// The instructions before `at`, earliest first, as long as they are contiguous.
fn before(insns: &BTreeMap<u64, u32>, at: u64) -> Vec<(u64, u32, u32)> {
    let mut out = Vec::new();
    let mut want = at;
    for (&a, &raw) in insns.range(..at).rev().take(WINDOW) {
        let Some((i, len)) = decode(raw) else { break };
        if a.wrapping_add(len as u64) != want {
            break;
        }
        out.push((a, i, len));
        want = a;
    }
    out.reverse();
    out
}

/// The targets of the jump `jump` at `at` (a JALR with no link), read through `read32`.
pub fn jump_table(
    insns: &BTreeMap<u64, u32>,
    at: u64,
    jump: u32,
    _entry: u64,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Vec<u64> {
    let Some((j, _)) = decode(jump) else {
        return Vec::new();
    };
    if j & 0x707f != 0x67 || bits(j, 31, 20) != 0 {
        return Vec::new();
    }
    let target = bits(j, 19, 15);
    let mut regs: [Option<Value>; 32] = [None; 32];
    regs[0] = Some(Value::Const(0));
    let mut bound: Option<(u32, u64)> = None;
    for (a, i, _) in before(insns, at) {
        let (rd, rs1, rs2) = (bits(i, 11, 7) as usize, bits(i, 19, 15), bits(i, 24, 20));
        let (f3, f7) = (bits(i, 14, 12), bits(i, 31, 25));
        let v = |r: u32| regs[r as usize];
        let new = match i & 0x7f {
            0x17 => Some(Value::Const(a.wrapping_add(crate::sem::imm_u(i) as u64))),
            0x37 => Some(Value::Const(crate::sem::imm_u(i) as u64)),
            0x13 | 0x1b if f3 == 0 => match v(rs1) {
                Some(Value::Const(c)) => {
                    let s = c.wrapping_add(crate::sem::imm_i(i) as u64);
                    Some(Value::Const(if i & 0x7f == 0x1b {
                        s as i32 as u64
                    } else {
                        s
                    }))
                }
                _ => None,
            },
            // SLLI xS, xI
            0x13 if f3 == 1 && bits(i, 31, 26) == 0 => Some(Value::Scaled {
                index: rs1,
                shift: bits(i, 25, 20),
            }),
            0x33 => match (f7, f3) {
                // ADD
                (0, 0) => match (v(rs1), v(rs2)) {
                    (Some(Value::Scaled { index, shift }), Some(Value::Const(t)))
                    | (Some(Value::Const(t)), Some(Value::Scaled { index, shift })) => {
                        Some(Value::Elem {
                            table: t,
                            index,
                            shift,
                        })
                    }
                    (
                        Some(Value::Entry {
                            table,
                            index,
                            shift,
                            bytes: 4,
                        }),
                        Some(Value::Const(base)),
                    )
                    | (
                        Some(Value::Const(base)),
                        Some(Value::Entry {
                            table,
                            index,
                            shift,
                            bytes: 4,
                        }),
                    ) => Some(Value::Rel {
                        table,
                        index,
                        shift,
                        base,
                    }),
                    _ => None,
                },
                // SH1ADD, SH2ADD, SH3ADD xS, xI, xT
                (0x10, 2 | 4 | 6) => match v(rs2) {
                    Some(Value::Const(t)) => Some(Value::Elem {
                        table: t,
                        index: rs1,
                        shift: f3 >> 1,
                    }),
                    _ => None,
                },
                _ => None,
            },
            // LW, LD (the entries)
            0x03 if (f3 == 2 || f3 == 3) && crate::sem::imm_i(i) == 0 => match v(rs1) {
                Some(Value::Elem {
                    table,
                    index,
                    shift,
                }) => Some(Value::Entry {
                    table,
                    index,
                    shift,
                    bytes: 4 << (f3 - 2),
                }),
                _ => None,
            },
            // the guard: BLTU tN, xI (n + 1 entries) or BGEU xI, tN (n)
            0x63 => {
                match (f3, v(rs1), v(rs2)) {
                    (6, Some(Value::Const(n)), _) => bound = Some((rs2, n.saturating_add(1))),
                    (7, _, Some(Value::Const(n))) => bound = Some((rs1, n)),
                    _ => {}
                }
                continue;
            }
            _ => None,
        };
        if rd != 0 {
            regs[rd] = new;
        }
    }
    let (table, index, shift, base) = match regs[target as usize] {
        Some(Value::Rel {
            table,
            index,
            shift,
            base,
        }) if shift == 2 => (table, index, shift, Some(base)),
        Some(Value::Entry {
            table,
            index,
            shift,
            bytes: 8,
        }) if shift == 3 => (table, index, shift, None),
        _ => return Vec::new(),
    };
    let Some((guarded, n)) = bound else {
        return Vec::new();
    };
    if guarded != index || n == 0 || n > MOST {
        return Vec::new();
    }
    let mut out = Vec::new();
    for k in 0..n {
        let at = table.wrapping_add(k << shift);
        let t = match base {
            Some(b) => {
                let Some(e) = read32(at) else { break };
                b.wrapping_add(e as i32 as u64)
            }
            None => {
                let (Some(lo), Some(hi)) = (read32(at), read32(at.wrapping_add(4))) else {
                    break;
                };
                lo as u64 | (hi as u64) << 32
            }
        };
        if t & 1 == 0 && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_table_behind_a_guard() {
        // 0x1000: li a5, 3; bltu a5, a0, +0x40; auipc a4, 0 (+0x100: the table at 0x1108); addi a4, a4, 0x100;
        // slli a5, a0, 2; add a5, a5, a4; lw a5, 0(a5); add a5, a5, a4; jr a5
        let code = [
            0x0030_0793u32,
            0x04a7_e063,
            0x0000_0717,
            0x1007_0713,
            0x0025_1793,
            0x00e7_87b3,
            0x0007_a783,
            0x00e7_87b3,
            0x0007_8067,
        ];
        let mut insns = BTreeMap::new();
        for (k, w) in code.iter().enumerate() {
            insns.insert(0x1000 + 4 * k as u64, *w);
        }
        let table = 0x1108u64;
        let entries = [0x10i32, 0x20, 0x30, -0x8];
        let mut read32 = |va: u64| {
            let k = (va.checked_sub(table)? / 4) as usize;
            entries.get(k).map(|e| *e as u32)
        };
        let t = jump_table(&insns, 0x1020, code[8], 0x1000, &mut read32);
        assert_eq!(t, vec![0x1118, 0x1128, 0x1138, 0x1100]);
    }
}
