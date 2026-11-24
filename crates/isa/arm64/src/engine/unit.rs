//! A unit: the code of one guest function, found by following what is reachable from its entry (as x86's,
//! `tm_isa_x86_64::engine::unit`). Instructions are 4 bytes; what each does comes from [`super::probe`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::probe::{Info, Kind, probe};

pub use tm_engine::shape::{Shape, shape};

/// Most instructions one unit may have (what is beyond is reached through other units).
pub const MAX_INSNS: usize = 20000;

/// ERET: the end of a path (what follows it is not reached from it).
const ERET: u32 = 0xd69f_03e0;

pub struct Block {
    pub start: u64,
    pub insns: Vec<u32>,
    /// address after the last instruction
    pub end: u64,
}

impl Block {
    /// The instructions with their addresses.
    pub fn at(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.insns
            .iter()
            .enumerate()
            .map(|(k, i)| (self.start + 4 * k as u64, *i))
    }
}

pub struct Unit {
    /// the function's entry
    pub entry: u64,
    /// in address order; `blocks[0]` need not be the entry
    pub blocks: Vec<Block>,
    pub index: HashMap<u64, usize>,
    /// Addresses at which the unit can be entered, the function's entry first. The others are where control comes
    /// back into the function from outside it: after a call, after an instruction the reference runs, the targets
    /// of indirect jumps seen so far, and the targets of edges that structured control flow cannot express.
    pub entries: Vec<u64>,
    /// lowest address and the address after the highest instruction
    pub lo: u64,
    pub hi: u64,
    pub insns: usize,
    pub has_indirect_jump: bool,
    /// the code runs at EL0
    pub el0: bool,
}

impl Unit {
    pub fn entry_index(&self, a: u64) -> Option<u32> {
        self.entries.iter().position(|e| *e == a).map(|k| k as u32)
    }
    /// Make `a` an entry (it must start a block). Returns false if it already was one or cannot be.
    pub fn add_entry(&mut self, a: u64) -> bool {
        if self.entries.contains(&a) || !self.index.contains_key(&a) {
            return false;
        }
        self.entries.push(a);
        true
    }
    /// What the last instruction of block `b` does.
    pub fn last(&self, b: usize) -> Info {
        let blk = &self.blocks[b];
        probe(*blk.insns.last().unwrap(), blk.end - 4, self.el0)
    }
}

/// Follow the code reachable from `entry` and from `more` (addresses known to be reached inside this function).
/// `decode(va)` gives the instruction at an address; `None` ends that path (it faults when it is run, or is reached
/// through the dispatcher). `leaves(t)`: a direct branch to `t` leaves this function (a tail call): its target is
/// not followed.
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<u32>,
    leaves: &dyn Fn(u64) -> bool,
    el0: bool,
) -> Option<Unit> {
    let mut insns: BTreeMap<u64, (u32, Info)> = BTreeMap::new();
    let mut leaders: BTreeSet<u64> = BTreeSet::new();
    let mut entries = vec![entry];
    let mut work = vec![entry];
    leaders.insert(entry);
    for &m in more {
        leaders.insert(m);
        work.push(m);
    }
    let mut has_indirect_jump = false;
    while let Some(mut a) = work.pop() {
        loop {
            if insns.contains_key(&a) || insns.len() >= MAX_INSNS {
                break;
            }
            let Some(i) = decode(a) else { break };
            // a zero word (UDF #0): zeroed memory after the code, not code
            if i == 0 {
                break;
            }
            let info = probe(i, a, el0);
            insns.insert(a, (i, info));
            let next = a.wrapping_add(4);
            match info.kind {
                // run by the reference; if it falls through, the function goes on after it
                Kind::Other => {
                    if i == ERET {
                        break;
                    }
                    leaders.insert(next);
                    entries.push(next);
                    a = next;
                }
                Kind::Undefined => break,
                Kind::Next => a = next,
                Kind::Call(_) | Kind::CallInd => {
                    leaders.insert(next);
                    entries.push(next);
                    a = next;
                }
                Kind::Branch(t) => {
                    if leaves(t) {
                        break;
                    }
                    leaders.insert(t);
                    a = t;
                }
                Kind::CondBranch(t) => {
                    leaders.insert(next);
                    if !leaves(t) {
                        leaders.insert(t);
                        work.push(t);
                    }
                    a = next;
                }
                Kind::Jump => {
                    has_indirect_jump = true;
                    break;
                }
                Kind::Ret => break,
            }
        }
    }
    if !insns.contains_key(&entry) {
        return None;
    }
    // blocks: runs of instructions from a leader to the next leader, a transfer of control, or the end of a path
    let mut blocks: Vec<Block> = Vec::new();
    let mut cur: Option<Block> = None;
    let mut ended = true;
    for (&a, &(i, info)) in &insns {
        let contiguous = cur.as_ref().is_some_and(|b| b.end == a);
        if leaders.contains(&a) || !contiguous || ended {
            if let Some(b) = cur.take() {
                blocks.push(b);
            }
            cur = Some(Block {
                start: a,
                insns: Vec::new(),
                end: a,
            });
        }
        let b = cur.as_mut().unwrap();
        b.insns.push(i);
        b.end = a.wrapping_add(4);
        ended = !matches!(info.kind, Kind::Next);
    }
    if let Some(b) = cur.take() {
        blocks.push(b);
    }
    let index: HashMap<u64, usize> = blocks
        .iter()
        .enumerate()
        .map(|(k, b)| (b.start, k))
        .collect();
    // the places learned inside the function are entries too (when they start a block)
    for &m in more {
        if index.contains_key(&m) && !entries.contains(&m) {
            entries.push(m);
        }
    }
    entries.retain(|e| index.contains_key(e));
    let mut seen = BTreeSet::new();
    entries.retain(|e| seen.insert(*e));
    let lo = blocks.first().unwrap().start;
    let hi = blocks.iter().map(|b| b.end).max().unwrap();
    Some(Unit {
        entry,
        blocks,
        index,
        entries,
        lo,
        hi,
        insns: insns.len(),
        has_indirect_jump,
        el0,
    })
}

/// The blocks control can go to from block `b` without leaving the unit or going through the head.
pub fn successors(u: &Unit, b: usize) -> Vec<usize> {
    let blk = &u.blocks[b];
    let info = u.last(b);
    let next = u.index.get(&blk.end).copied();
    let to = |t: u64| u.index.get(&t).copied();
    let mut s: Vec<usize> = match info.kind {
        Kind::Next => next.into_iter().collect(),
        Kind::Branch(t) => to(t).into_iter().collect(),
        Kind::CondBranch(t) => to(t).into_iter().chain(next).collect(),
        Kind::Call(_) | Kind::CallInd => next.into_iter().collect(),
        Kind::Jump | Kind::Ret | Kind::Other | Kind::Undefined => Vec::new(),
    };
    s.dedup();
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loop with a call in it, and a return: the blocks, the entries (the function's, after the call), the edges.
    #[test]
    fn a_loop_with_a_call() {
        // 0x1000: mov x1, #0        (movz x1, #0)
        // 0x1004: add x1, x1, #1
        // 0x1008: bl 0x2000
        // 0x100c: cmp x1, #10
        // 0x1010: b.ne 0x1004
        // 0x1014: ret
        let code: HashMap<u64, u32> = [
            (0x1000, 0xd280_0001),
            (0x1004, 0x9100_0421),
            (0x1008, 0x9400_03fe),
            (0x100c, 0xf100_283f),
            (0x1010, 0x54ff_ffa1),
            (0x1014, 0xd65f_03c0),
        ]
        .into_iter()
        .collect();
        let mut decode = |a: u64| code.get(&a).copied();
        let leaves = |t: u64| t >= 0x2000;
        let u = discover(0x1000, &[], &mut decode, &leaves, false).unwrap();
        let starts: Vec<u64> = u.blocks.iter().map(|b| b.start).collect();
        assert_eq!(starts, vec![0x1000, 0x1004, 0x100c, 0x1014]);
        assert_eq!(u.entries, vec![0x1000, 0x100c]);
        assert_eq!((u.lo, u.hi, u.insns), (0x1000, 0x1018, 6));
        assert_eq!(successors(&u, 0), vec![1]);
        assert_eq!(successors(&u, 1), vec![2]);
        assert_eq!(successors(&u, 2), vec![1, 3]);
        assert!(successors(&u, 3).is_empty());
    }
}
