//! The targets of a `switch`'s jump table behind an AArch64 indirect jump (as x86-64's `unit::jump_table` finds
//! them for its shapes), so that the targets are entries of the unit and the jump stays inside it (through the unit's
//! table of entries) instead of leaving for the dispatcher each time. The shapes compilers give:
//!
//! ```text
//! cmp  wI, #n ; b.hi default            (n + 1 entries; b.hs: n)
//! adrp xT, table ; add xT, xT, :lo12:table
//! ldrb wE, [xT, wI, uxtw]               (or ldrh ... uxtw #1, ldr / ldrsw ... #2; signed or not)
//! adr  xB, base                          (or the table itself: adrp + add)
//! add  xJ, xB, wE, sxtb #2               (any extension and shift; or a shifted register)
//! br   xJ
//! ```
//!
//! Each entry is read from guest memory when the unit is translated (the page is taken with the translation). A
//! target that is not really one costs a block that is never run; a target that is missed is learned when it is
//! jumped to. Without the guard nothing is recovered.

use std::collections::BTreeMap;

use crate::fp::{bit, bits};

/// The most entries read.
const MOST: u64 = 1024;

/// What the instructions just before the jump give a register: an address, or a loaded table entry.
#[derive(Clone, Copy, Debug)]
enum Value {
    Addr(u64),
    /// an entry of `bytes` bytes (signed or not) loaded from `table` + (index register `index` << `shift`)
    Entry {
        table: u64,
        index: u32,
        bytes: u32,
        signed: bool,
        shift: u32,
    },
}

/// The instructions before `at`, nearest first, as long as they are contiguous.
fn before(insns: &BTreeMap<u64, u32>, at: u64) -> Vec<(u64, u32)> {
    let mut out = Vec::new();
    let mut want = at;
    for (&a, &i) in insns.range(..at).rev().take(24) {
        if a + 4 != want {
            break;
        }
        out.push((a, i));
        want = a;
    }
    out
}

/// The register an instruction writes as its Rd (an X or W register: the same number), for the forms that matter
/// here; others that write it make the value unknown.
fn writes(i: u32, r: u32, at: u64) -> bool {
    let info = crate::probe::probe(i, at, true);
    r < 31 && info.defs & (1 << r) != 0
}

/// The value register `r` has after the instructions `back[from..]` (nearest first), if one of the shapes.
fn value(back: &[(u64, u32)], from: usize, r: u32, depth: u32) -> Option<Value> {
    if depth > 3 {
        return None;
    }
    let k = (from..back.len()).find(|&k| writes(back[k].1, r, back[k].0))?;
    let (at, i) = back[k];
    let rn = bits(i, 9, 5);
    // ADR
    if i & 0x9f00_0000 == 0x1000_0000 {
        let imm = ((bits(i, 23, 5) << 2 | bits(i, 30, 29)) as i64) << 43 >> 43;
        return Some(Value::Addr(at.wrapping_add(imm as u64)));
    }
    // ADRP
    if i & 0x9f00_0000 == 0x9000_0000 {
        let imm = ((bits(i, 23, 5) << 2 | bits(i, 30, 29)) as i64) << 43 >> 43;
        return Some(Value::Addr((at & !0xfff).wrapping_add((imm << 12) as u64)));
    }
    // ADD (immediate), 64-bit
    if i & 0xff80_0000 == 0x9100_0000 {
        let imm = (bits(i, 21, 10) as u64) << (12 * bit(i, 22));
        let Value::Addr(b) = value(back, k + 1, rn, depth + 1)? else {
            return None;
        };
        return Some(Value::Addr(b.wrapping_add(imm)));
    }
    // LDRB, LDRH, LDR (32 and 64), LDRSB, LDRSH, LDRSW (register offset)
    if i & 0x3f20_0c00 == 0x3820_0800 {
        let size = bits(i, 31, 30);
        let opc = bits(i, 23, 22);
        if opc == 0 || (size == 3 && opc != 1) || (size == 2 && opc == 3) {
            return None;
        }
        // (the index extended from 32 bits, or a 64-bit register)
        if !matches!(bits(i, 15, 13), 0b010 | 0b011 | 0b110 | 0b111) {
            return None;
        }
        let Value::Addr(table) = value(back, k + 1, rn, depth + 1)? else {
            return None;
        };
        return Some(Value::Entry {
            table,
            index: bits(i, 20, 16),
            bytes: 1 << size,
            signed: opc >= 2,
            shift: if bit(i, 12) != 0 { size } else { 0 },
        });
    }
    None
}

/// The entries a guard on the index register allows: a `b.hi` or `b.ls` (n + 1 entries), `b.hs` or `b.lo` (n)
/// whose nearest flag-setting instruction before it (`run`: nearest first, from the branch) is `cmp wI, #n`.
fn guard_at(run: &[(u64, u32)], index: u32) -> Option<u64> {
    let (_, b) = *run.first()?;
    if b & 0xff00_0010 != 0x5400_0000 || !matches!(b & 0xf, 0b1000 | 0b1001 | 0b0010 | 0b0011) {
        return None;
    }
    // (the flags the branch reads: the nearest instruction before it that sets them)
    let (_, cmp) = *run[1..]
        .iter()
        .take(6)
        .find(|(a, i)| crate::probe::probe(*i, *a, true).defs & crate::probe::FLAGS != 0)?;
    // SUBS (immediate) to the zero register
    if cmp & 0x7f80_001f != 0x7100_001f || bits(cmp, 9, 5) != index {
        return None;
    }
    let n = (bits(cmp, 21, 10) as u64) << (12 * bit(cmp, 22));
    Some(if matches!(b & 0xf, 0b1000 | 0b1001) {
        n + 1
    } else {
        n
    })
}

/// The guard on the index register: in the instructions just before the jump; or else (the guard is in a block that
/// branches to the jump's) any guard on that register in the code found so far, if they all allow the same number.
fn guard(back: &[(u64, u32)], insns: &BTreeMap<u64, u32>, index: u32) -> Option<u64> {
    if let Some(n) = (0..back.len())
        .filter(|&k| matches!(back[k].1 & 0xff00_001f, 0x5400_0008 | 0x5400_0002))
        .find_map(|k| guard_at(&back[k..], index))
    {
        return Some(n);
    }
    // where the jump's block starts: after the nearest instruction before it that does not simply go on (a branch,
    // a call, a return, BRK)
    let start = back
        .iter()
        .position(|(a, i)| crate::probe::probe(*i, *a, true).kind != crate::probe::Kind::Next)
        .map(|k| back[k].0 + 4)
        .unwrap_or_else(|| back.last().map_or(0, |b| b.0));
    // a guard whose branch falls through to that block, or goes on to it by a direct branch
    let leads = |g: u64| -> bool {
        let mut a = g + 4;
        for _ in 0..8 {
            if a == start {
                return true;
            }
            let Some(&i) = insns.get(&a) else {
                return false;
            };
            if i & 0xfc00_0000 == 0x1400_0000 {
                let t = a.wrapping_add(((((i & 0x03ff_ffff) as i64) << 38) >> 36) as u64);
                return t == start;
            }
            if crate::probe::probe(i, a, true).kind != crate::probe::Kind::Next {
                return false;
            }
            a += 4;
        }
        false
    };
    for (&a, &i) in insns {
        if i & 0xff00_0010 != 0x5400_0000 {
            continue;
        }
        // (out of range: the default, the jump's block after it; in range: a branch to the jump's block)
        let to = a.wrapping_add((((bits(i, 23, 5) as i64) << 45) >> 43) as u64);
        let ok = match i & 0xf {
            0b1000 | 0b0010 => leads(a),
            0b1001 | 0b0011 => to == start,
            _ => false,
        };
        if !ok {
            continue;
        }
        let mut run = vec![(a, i)];
        run.extend(before(insns, a).into_iter().take(6));
        if let Some(n) = guard_at(&run, index) {
            return Some(n);
        }
    }
    let mut found: Option<u64> = None;
    for (&a, &i) in insns {
        if i & 0xff00_0010 != 0x5400_0000 {
            continue;
        }
        if !matches!(i & 0xff00_001f, 0x5400_0008 | 0x5400_0002) {
            continue;
        }
        let mut run = vec![(a, i)];
        run.extend(before(insns, a).into_iter().take(6));
        if let Some(n) = guard_at(&run, index) {
            if found.is_some_and(|f| f != n) {
                return None;
            }
            found = Some(n);
        }
    }
    found
}

/// The targets of the jump table behind the indirect jump `jump` (BR) at `at`, or none.
pub fn jump_table(
    insns: &BTreeMap<u64, u32>,
    at: u64,
    jump: u32,
    entry: u64,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Vec<u64> {
    // BR Xn
    if jump & 0xffff_fc1f != 0xd61f_0000 {
        return Vec::new();
    }
    let back = before(insns, at);
    let t = bits(jump, 9, 5);
    let Some(k) = (0..back.len()).find(|&k| writes(back[k].1, t, back[k].0)) else {
        return Vec::new();
    };
    let i = back[k].1;
    // ADD (extended register) or ADD (shifted register, LSL), 64-bit: Xt = Xb + extend(Re) << s
    let (rb, re, ext, s) = if i & 0xffe0_0000 == 0x8b20_0000 {
        (
            bits(i, 9, 5),
            bits(i, 20, 16),
            Some(bits(i, 15, 13)),
            bits(i, 12, 10),
        )
    } else if i & 0xffe0_0000 == 0x8b00_0000 {
        (bits(i, 9, 5), bits(i, 20, 16), None, bits(i, 15, 10))
    } else {
        return Vec::new();
    };
    if s > 4 {
        return Vec::new();
    }
    // (either operand may be the base)
    let (base, ent) = match (value(&back, k + 1, rb, 0), value(&back, k + 1, re, 0)) {
        (Some(Value::Addr(b)), Some(e @ Value::Entry { .. })) => (b, e),
        (Some(e @ Value::Entry { .. }), Some(Value::Addr(b))) if ext.is_none() && s == 0 => (b, e),
        _ => return Vec::new(),
    };
    let Value::Entry {
        table,
        index,
        bytes,
        signed,
        shift,
    } = ent
    else {
        return Vec::new();
    };
    let Some(n) = guard(&back, insns, index) else {
        return Vec::new();
    };
    let plausible = |t: u64| t >= entry && t - entry < 0x1_0000 && t & 3 == 0;
    let mut targets = Vec::new();
    for k in 0..n.min(MOST) {
        let a = table.wrapping_add(k << shift);
        // (read as aligned words: an entry is within one)
        let Some(w) = read32(a & !3) else { break };
        let raw = (w >> (8 * (a & 3))) as u64;
        let v = match (bytes, signed) {
            (1, false) => raw & 0xff,
            (1, true) => raw as u8 as i8 as i64 as u64,
            (2, false) => raw & 0xffff,
            (2, true) => raw as u16 as i16 as i64 as u64,
            (4, false) => raw & 0xffff_ffff,
            (4, true) => raw as u32 as i32 as i64 as u64,
            // (64-bit entries: two words)
            _ => {
                let Some(hi) = read32((a & !3) + 4) else {
                    break;
                };
                (raw & 0xffff_ffff) | (hi as u64) << 32
            }
        };
        let v = match ext {
            Some(0b000) => v & 0xff,
            Some(0b001) => v & 0xffff,
            Some(0b010) => v & 0xffff_ffff,
            Some(0b100) => v as u8 as i8 as i64 as u64,
            Some(0b101) => v as u16 as i16 as i64 as u64,
            Some(0b110) => v as u32 as i32 as i64 as u64,
            _ => v,
        };
        let target = base.wrapping_add(v << s);
        if !plausible(target) {
            break;
        }
        targets.push(target);
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GCC's shape: a byte table of offsets in words from a label, sign-extended.
    #[test]
    fn a_byte_table_of_word_offsets() {
        let at = 0x40_0000u64;
        let code = [
            0x7100_0c1f, // cmp w0, #3
            0x5400_0108, // b.hi +32
            0x9000_0001, // adrp x1, (this page)
            0x9140_0021, // add x1, x1, #0x0, lsl #12 -> page + 0 (table below at page + 0x100: set by the next)
            0x3860_4822, // ldrb w2, [x1, w0, uxtw]
            0x1000_0003, // adr x3, here (the base)
            0x8b22_8862, // add x2, x3, w2, sxtb #2
            0xd61f_0040, // br x2
        ];
        let mut insns = BTreeMap::new();
        for (k, w) in code.iter().enumerate() {
            insns.insert(at + 4 * k as u64, *w);
        }
        // the table at the page's start: offsets 1, 2, 3, 4 words from the ADR's address (at + 20)
        let mut read = |a: u64| if a == at { Some(0x0403_0201) } else { None };
        let t = jump_table(&insns, at + 28, code[7], at, &mut read);
        let base = at + 20;
        assert_eq!(t, vec![base + 4, base + 8, base + 12, base + 16]);
    }
}
