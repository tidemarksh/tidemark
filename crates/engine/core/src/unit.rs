//! A unit: the code of one guest function, found by following what is reachable from its entry, and its control
//! flow in the structured form wasm needs. What each instruction does to control flow comes from the instruction
//! set ([`Insns`]); the search and the blocks are the same for every one.

use std::collections::{BTreeMap, BTreeSet, HashMap};

pub use crate::shape::{Shape, shape};

/// Most instructions one unit may have (what is beyond is reached through other units).
pub const MAX_INSNS: usize = 20000;

/// What an instruction does to control flow, as the search for a function's code sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// goes on to the next instruction
    Next,
    /// a call (to this address if it is direct): the function goes on after it, when the callee returns
    Call(Option<u64>),
    /// a direct jump to this address
    Branch(u64),
    /// a conditional direct jump to this address, or on to the next instruction
    CondBranch(u64),
    /// an indirect jump (its targets may come from a jump table)
    Jump,
    /// a return, or anything else that leaves the function's code with nothing after it
    End,
    /// run by the reference, not translated; `falls_through`: the function may go on after it
    Reference { falls_through: bool },
}

/// The instruction set as the search for a function's code sees it.
pub trait Insns {
    type Insn: Copy;
    /// The address after the instruction at `at`.
    fn next(&self, at: u64, i: &Self::Insn) -> u64;
    fn flow(&self, at: u64, i: &Self::Insn) -> Flow;
    /// Zeroed memory after the code, not code (its path ends there).
    fn is_padding(&self, i: &Self::Insn) -> bool;
    /// The targets of the jump table behind the indirect jump `jump` at `at`, if the code before it (`insns`, by
    /// address) has a shape compilers give a `switch`; `read32` reads guest memory.
    fn jump_table(
        &self,
        _insns: &BTreeMap<u64, Self::Insn>,
        _at: u64,
        _jump: &Self::Insn,
        _entry: u64,
        _read32: &mut dyn FnMut(u64) -> Option<u32>,
    ) -> Vec<u64> {
        Vec::new()
    }
}

pub struct Block<I> {
    pub start: u64,
    /// the instructions with their addresses
    pub insns: Vec<(u64, I)>,
    /// address after the last instruction
    pub end: u64,
}

impl<I: Copy> Block<I> {
    /// The instructions with their addresses.
    pub fn at(&self) -> impl Iterator<Item = (u64, I)> + '_ {
        self.insns.iter().copied()
    }
}

pub struct Unit<I> {
    /// the function's entry
    pub entry: u64,
    /// in address order; `blocks[0]` need not be the entry
    pub blocks: Vec<Block<I>>,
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
    /// Places of the function its code goes to that had not run when it was found (`discover`'s `ran`): the unit
    /// leaves there, naming itself, and the dispatcher translates it again with them once they run.
    pub cold: BTreeSet<u64>,
}

impl<I> Unit<I> {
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
}

/// Follow the code reachable from `entry` and from `more` (addresses known to be reached inside this function).
/// `decode(va)` gives the instruction at an address; `None` ends that path (it faults when it is run, or is reached
/// through the dispatcher). `leaves(t)`: a direct jump to `t` leaves this function (a tail call): its target is not
/// followed. `read32(va)`: four bytes of guest memory (jump tables are read: their targets are entries from the
/// start, instead of being learned one execution at a time). `ran(va)`: code has run at the address (the stage marks
/// where it starts its blocks): a conditional branch's target, the way on after it and the place a call returns to are
/// followed only if it has (or they are entries, or among `more`); the others are the unit's `cold` places.
/// (2026-11-28, x86-64, Rust's build at 8 processors: 49% of the instructions a whole function's unit holds had run
/// by the build's end.)
pub fn discover<S: Insns>(
    set: &S,
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<S::Insn>,
    leaves: &dyn Fn(u64) -> bool,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
    ran: &dyn Fn(u64) -> bool,
) -> Option<Unit<S::Insn>> {
    let mut cold: BTreeSet<u64> = BTreeSet::new();
    let follow = |t: u64| t == entry || more.contains(&t) || ran(t);
    let mut insns: BTreeMap<u64, S::Insn> = BTreeMap::new();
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
            if set.is_padding(&i) {
                break;
            }
            insns.insert(a, i);
            let next = set.next(a, &i);
            match set.flow(a, &i) {
                Flow::Next => a = next,
                // (after a call, and after what the reference runs, the function is entered again)
                Flow::Call(_)
                | Flow::Reference {
                    falls_through: true,
                } => {
                    if matches!(set.flow(a, &i), Flow::Call(_)) && !follow(next) {
                        cold.insert(next);
                        break;
                    }
                    leaders.insert(next);
                    entries.push(next);
                    a = next;
                }
                // (an unconditional branch is followed whether its target has run or not: one to code that has not run
                // is often a tail call to a function not known as one yet, which must become a unit of its own, not a
                // cold place of this one. 2026-11-30, unkernel's image: taking such targets as cold places made the
                // runtime's look-ups of indirect calls' targets ten times as many, a bash loop 14% slower)
                Flow::Branch(t) => {
                    if leaves(t) {
                        break;
                    }
                    leaders.insert(t);
                    a = t;
                }
                Flow::CondBranch(t) => {
                    if !leaves(t) {
                        if follow(t) {
                            leaders.insert(t);
                            work.push(t);
                        } else {
                            cold.insert(t);
                        }
                    }
                    if !follow(next) {
                        cold.insert(next);
                        break;
                    }
                    leaders.insert(next);
                    a = next;
                }
                Flow::Jump => {
                    has_indirect_jump = true;
                    for t in set.jump_table(&insns, a, &i, entry, read32) {
                        if !leaders.contains(&t) || !entries.contains(&t) {
                            leaders.insert(t);
                            entries.push(t);
                            work.push(t);
                        }
                    }
                    break;
                }
                Flow::End
                | Flow::Reference {
                    falls_through: false,
                } => break,
            }
        }
    }
    if !insns.contains_key(&entry) {
        return None;
    }
    // (a cold place reached along a way that ran too is a block of the unit like any other)
    cold.retain(|c| {
        if insns.contains_key(c) {
            leaders.insert(*c);
            false
        } else {
            true
        }
    });
    // blocks: runs of instructions from a leader to the next leader, a transfer of control, or the end of a path
    let mut blocks = Vec::new();
    let mut cur: Option<Block<S::Insn>> = None;
    for (&a, i) in &insns {
        let contiguous = cur.as_ref().is_some_and(|b| b.end == a);
        if leaders.contains(&a) || !contiguous {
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
        b.insns.push((a, *i));
        b.end = set.next(a, i);
        if set.flow(a, i) != Flow::Next {
            blocks.push(cur.take().unwrap());
        }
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
    let mut seen = BTreeSet::new();
    entries.retain(|e| index.contains_key(e) && seen.insert(*e));
    for &m in more {
        if index.contains_key(&m) && seen.insert(m) {
            entries.push(m);
        }
    }
    let lo = *insns.keys().next().unwrap();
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
        cold,
    })
}

/// The targets the unit's code calls, or jumps to outside itself (sorted: each gets a slot, so that the code calls or
/// jumps to its unit directly), and of those, the ones it calls. Not its cold places: there it leaves, naming itself.
pub fn callees<S: Insns>(set: &S, u: &Unit<S::Insn>) -> (Vec<u64>, std::collections::HashSet<u64>) {
    let mut callees: Vec<u64> = Vec::new();
    let mut calls: std::collections::HashSet<u64> = Default::default();
    for b in &u.blocks {
        for (a, i) in &b.insns {
            match set.flow(*a, i) {
                Flow::Call(Some(t)) => {
                    calls.insert(t);
                    callees.push(t);
                }
                Flow::Branch(t) | Flow::CondBranch(t)
                    if !u.index.contains_key(&t) && !u.cold.contains(&t) =>
                {
                    callees.push(t)
                }
                _ => {}
            }
        }
    }
    callees.sort_unstable();
    callees.dedup();
    (callees, calls)
}

/// The blocks control can go to from block `b` without leaving the unit or going through the head, in the order
/// (taken or only, fall-through).
pub fn successors<S: Insns>(set: &S, u: &Unit<S::Insn>, b: usize) -> Vec<usize> {
    let blk = &u.blocks[b];
    let (at, last) = blk.insns.last().unwrap();
    let inside = |a: u64| u.index.get(&a).copied();
    match set.flow(*at, last) {
        Flow::Next | Flow::Call(_) => inside(blk.end).into_iter().collect(),
        Flow::Branch(t) => inside(t).into_iter().collect(),
        Flow::CondBranch(t) => {
            let mut v: Vec<usize> = inside(t).into_iter().collect();
            if let Some(n) = inside(blk.end)
                && !v.contains(&n)
            {
                v.push(n);
            }
            v
        }
        Flow::Jump | Flow::End | Flow::Reference { .. } => Vec::new(),
    }
}

/// The entries that structured control flow makes necessary (the targets of the edges it cannot express) are added
/// to the unit: after this its entries are final.
pub fn settle_entries<S: Insns>(set: &S, unit: &mut Unit<S::Insn>) {
    let root = unit.blocks.len();
    loop {
        let mut succ: Vec<Vec<usize>> = (0..root).map(|b| successors(set, unit, b)).collect();
        succ.push(unit.entries.iter().map(|e| unit.index[e]).collect());
        let shp = shape(&succ, root);
        let targets: Vec<u64> = shp.cut.iter().map(|&(_, t)| unit.blocks[t].start).collect();
        let mut grew = false;
        for t in targets {
            grew |= unit.add_entry(t);
        }
        if !grew {
            return;
        }
    }
}
