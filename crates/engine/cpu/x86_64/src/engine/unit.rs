//! A unit: the code of one guest function, found by following what is reachable from its entry, and its control
//! flow in the structured form wasm needs.

use iced_x86::{FlowControl, Instruction};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Most instructions one unit may have (what is beyond is reached through other units).
pub const MAX_INSNS: usize = 20000;

pub struct Block {
    pub start: u64,
    pub insns: Vec<Instruction>,
    /// address after the last instruction
    pub end: u64,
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
    /// Places in the function its code goes to that have not run: the unit leaves there, and the dispatcher learns
    /// them (as the targets of indirect jumps), so that the unit is translated again with them once they run often.
    pub cold: BTreeSet<u64>,
}

impl Unit {
    pub fn entry_index(&self, a: u64) -> Option<u32> {
        self.entries.iter().position(|e| *e == a).map(|k| k as u32)
    }
    /// Make `a` an entry (it must start a block). Returns false if it already was one or cannot be.
    /// The same code with other entries (for the unit's second function).
    pub fn with_entries(&self, entries: Vec<u64>) -> Unit {
        Unit {
            entry: self.entry,
            blocks: self
                .blocks
                .iter()
                .map(|b| Block {
                    start: b.start,
                    insns: b.insns.clone(),
                    end: b.end,
                })
                .collect(),
            index: self.index.clone(),
            entries,
            lo: self.lo,
            hi: self.hi,
            insns: self.insns,
            has_indirect_jump: self.has_indirect_jump,
            cold: self.cold.clone(),
        }
    }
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
/// through the dispatcher).
/// `leaves(t)`: a direct jump to `t` leaves this function (a tail call): its target is not followed.
/// `read32(va)`: four bytes of guest memory (the jump tables of `switch` statements are read: their targets are
/// entries from the start, instead of being learned one execution at a time).
/// `ran(va)`: the instruction there has run. A branch's target, the way on after a conditional branch, and the place a
/// call returns to are followed only if they have (or are among `more`): the others are `Unit::cold`.
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<Instruction>,
    is_terminal: &dyn Fn(&Instruction) -> bool,
    leaves: &dyn Fn(u64) -> bool,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
    ran: &dyn Fn(u64) -> bool,
) -> Option<Unit> {
    let mut insns: BTreeMap<u64, Instruction> = BTreeMap::new();
    let mut cold: BTreeSet<u64> = BTreeSet::new();
    let follow = |t: u64| ran(t) || more.contains(&t);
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
            // two zero bytes (`add [rax], al`): zeroed memory after the code, not code
            if i.len() == 2
                && i.mnemonic() == iced_x86::Mnemonic::Add
                && i.memory_base() == iced_x86::Register::RAX
                && i.memory_index() == iced_x86::Register::None
                && i.memory_displacement64() == 0
                && i.op1_register() == iced_x86::Register::AL
                && i.op0_kind() == iced_x86::OpKind::Memory
            {
                break;
            }
            insns.insert(a, i);
            let next = i.next_ip();
            if is_terminal(&i) {
                // run by the reference; if it falls through, the function goes on after it (a system call comes
                // back after itself, as a call does)
                if i.flow_control() == FlowControl::Next
                    || i.mnemonic() == iced_x86::Mnemonic::Syscall
                {
                    leaders.insert(next);
                    entries.push(next);
                    a = next;
                    continue;
                }
                break;
            }
            match i.flow_control() {
                FlowControl::Next => a = next,
                FlowControl::Call | FlowControl::IndirectCall => {
                    if !follow(next) {
                        cold.insert(next);
                        break;
                    }
                    leaders.insert(next);
                    entries.push(next);
                    a = next;
                }
                FlowControl::UnconditionalBranch => {
                    let t = i.near_branch_target();
                    if leaves(t) {
                        break;
                    }
                    if !follow(t) {
                        cold.insert(t);
                        break;
                    }
                    leaders.insert(t);
                    a = t;
                }
                FlowControl::ConditionalBranch => {
                    let t = i.near_branch_target();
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
                FlowControl::IndirectBranch => {
                    has_indirect_jump = true;
                    for t in jump_table(&insns, &i, entry, read32) {
                        if !leaders.contains(&t) || !entries.contains(&t) {
                            leaders.insert(t);
                            entries.push(t);
                            work.push(t);
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
    }
    if !insns.contains_key(&entry) {
        return None;
    }
    // blocks: runs of instructions from a leader to the next leader or the end of a path
    let mut blocks = Vec::new();
    let mut cur: Option<Block> = None;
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
        b.insns.push(*i);
        b.end = i.next_ip();
        if is_terminal(i) || !matches!(i.flow_control(), FlowControl::Next) {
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
    let mut seen = BTreeSet::new();
    entries.retain(|e| index.contains_key(e) && seen.insert(*e));
    for &m in more {
        if index.contains_key(&m) && seen.insert(m) {
            entries.push(m);
        }
    }
    // (code that has run after all, through another way)
    cold.retain(|t| !index.contains_key(t));
    // (the unit's range holds the places it leaves for: the dispatcher learns only places inside it)
    let lo = (*insns.keys().next().unwrap()).min(cold.first().copied().unwrap_or(u64::MAX));
    let hi = insns
        .values()
        .map(|i| i.next_ip())
        .max()
        .unwrap()
        .max(cold.last().map_or(0, |t| t + 1));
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

/// The targets of the jump table behind an indirect jump, when the code before the jump is one of the shapes
/// compilers give a `switch`:
///
/// ```text
/// lea B, [rip + T] ... movsxd R, dword [B + I*4] ; add R, B ; jmp R      (position-independent: T + entry)
/// jmp qword [T + I*8]                                                      (absolute entries)
/// ```
///
/// The number of entries is taken from the comparison that guards the jump (`cmp I, n` and `ja` / `jae` just
/// before); without one nothing is recovered. Entries must point into the function (at most 64 KiB after its
/// entry). A target that is not really one costs a block that is never run; a target that is missed is learned
/// when it is jumped to.
fn jump_table(
    insns: &BTreeMap<u64, Instruction>,
    jump: &Instruction,
    entry: u64,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Vec<u64> {
    use iced_x86::{Mnemonic, OpKind, Register};
    const MOST: u64 = 1024;
    let plausible = |t: u64| t >= entry && t - entry < 0x1_0000;
    let mut targets = Vec::new();
    // the instructions just before the jump (in address order, contiguous)
    let mut back: Vec<&Instruction> = Vec::new();
    let mut at = jump.ip();
    for (&a, i) in insns.range(..jump.ip()).rev().take(16) {
        if i.next_ip() != at {
            break;
        }
        back.push(i);
        at = a;
    }
    // the guard: cmp I, n followed by ja (n + 1 entries) or jae (n entries)
    let mut entries = 0u64;
    for w in back.windows(2) {
        let (jcc, cmp) = (w[0], w[1]);
        if cmp.mnemonic() == Mnemonic::Cmp
            && cmp.op0_kind() == OpKind::Register
            && matches!(
                cmp.op1_kind(),
                OpKind::Immediate8
                    | OpKind::Immediate8to32
                    | OpKind::Immediate8to64
                    | OpKind::Immediate32
                    | OpKind::Immediate32to64
            )
        {
            let n = cmp.immediate(1);
            entries = match jcc.mnemonic() {
                Mnemonic::Ja => n + 1,
                Mnemonic::Jae => n,
                _ => 0,
            };
            if entries != 0 {
                break;
            }
        }
    }
    // (a computed goto through a register: mov R, [T + I*8] ... jmp R, without a guard)
    if entries == 0 && jump.op0_kind() == OpKind::Register {
        let r = jump.op0_register().full_register();
        if let Some(ld) = back.iter().find(|i| {
            i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Register
                && i.op0_register().full_register() == r
                && i.op1_kind() == OpKind::Memory
                && i.memory_base() == Register::None
                && i.memory_index() != Register::None
                && i.memory_index_scale() == 8
        }) {
            let table = ld.memory_displacement64();
            for k in 0..256 {
                let (Some(lo), Some(hi)) = (read32(table + 8 * k), read32(table + 8 * k + 4))
                else {
                    break;
                };
                let t = (hi as u64) << 32 | lo as u64;
                if !plausible(t) {
                    break;
                }
                targets.push(t);
            }
            targets.sort_unstable();
            targets.dedup();
            return targets;
        }
    }
    // (no guard: the table of a computed goto, indexed by a byte: its entries are read while they point into the
    // function, at most 256)
    let mut unguarded = false;
    if entries == 0
        && jump.op0_kind() == OpKind::Memory
        && jump.memory_base() == Register::None
        && jump.memory_index() != Register::None
        && jump.memory_index_scale() == 8
    {
        entries = 256;
        unguarded = true;
    }
    if entries == 0 || entries > MOST {
        return targets;
    }
    // absolute: jmp [T + I*8] (no base register)
    if jump.op0_kind() == OpKind::Memory {
        if jump.memory_base() == Register::None
            && jump.memory_index() != Register::None
            && jump.memory_index_scale() == 8
        {
            let table = jump.memory_displacement64();
            for k in 0..entries {
                let (Some(lo), Some(hi)) = (read32(table + 8 * k), read32(table + 8 * k + 4))
                else {
                    break;
                };
                let t = (hi as u64) << 32 | lo as u64;
                if !plausible(t) {
                    // (entries of a computed goto that point to the function's cold part elsewhere are left out)
                    if unguarded {
                        continue;
                    }
                    break;
                }
                targets.push(t);
            }
        }
        targets.sort_unstable();
        targets.dedup();
        return targets;
    }
    if jump.op0_kind() != OpKind::Register {
        return targets;
    }
    // position-independent
    let full = |r: Register| r.full_register();
    let target_reg = full(jump.op0_register());
    // add X, Y with X the jump's register: one of X, Y is the table's base, the other the loaded entry
    let Some(add) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Add
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Register
            && full(i.op0_register()) == target_reg
    }) else {
        return targets;
    };
    let pair = [full(add.op0_register()), full(add.op1_register())];
    // movsxd E, dword [B + I*4] with {E, B} the pair
    let Some(load) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Movsxd
            && i.op1_kind() == OpKind::Memory
            && i.memory_index_scale() == 4
            && i.memory_displacement64() == 0
            && {
                let (e, b) = (full(i.op0_register()), full(i.memory_base()));
                (e == pair[0] && b == pair[1])
                    || (e == pair[1] && b == pair[0])
                    || (e == b && pair.contains(&e))
            }
    }) else {
        return targets;
    };
    let base = full(load.memory_base());
    // lea B, [rip + T]
    let Some(lea) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Lea
            && full(i.op0_register()) == base
            && i.is_ip_rel_memory_operand()
    }) else {
        return targets;
    };
    let table = lea.ip_rel_memory_address();
    for k in 0..entries {
        let Some(e) = read32(table + 4 * k) else {
            break;
        };
        let t = table.wrapping_add(e as i32 as i64 as u64);
        if !plausible(t) {
            break;
        }
        targets.push(t);
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// The successors of a block inside the unit (by block index), in the order (taken or only, fall-through).
pub fn successors(u: &Unit, b: usize, is_terminal: &dyn Fn(&Instruction) -> bool) -> Vec<usize> {
    let blk = &u.blocks[b];
    let last = blk.insns.last().unwrap();
    let inside = |a: u64| u.index.get(&a).copied();
    if is_terminal(last) {
        return Vec::new();
    }
    match last.flow_control() {
        FlowControl::Next | FlowControl::Call | FlowControl::IndirectCall => {
            inside(blk.end).into_iter().collect()
        }
        FlowControl::UnconditionalBranch => inside(last.near_branch_target()).into_iter().collect(),
        FlowControl::ConditionalBranch => {
            let mut v: Vec<usize> = inside(last.near_branch_target()).into_iter().collect();
            if let Some(n) = inside(blk.end)
                && !v.contains(&n)
            {
                v.push(n);
            }
            v
        }
        _ => Vec::new(),
    }
}

/// The shape of the control flow for emission (after "Beyond Relooper", Ramsey 2022): the dominator tree, the loop
/// headers, the merge nodes, and the edges that must leave the unit because the flow graph is not reducible there.
pub struct Shape {
    /// reverse postorder number of each block (usize::MAX: not reachable from the entry)
    pub rpo: Vec<usize>,
    pub children: Vec<Vec<usize>>,
    pub loop_header: Vec<bool>,
    pub merge: Vec<bool>,
    /// edges (from, to) that are cut: taken through the dispatcher
    pub cut: BTreeSet<(usize, usize)>,
}

pub fn shape(succ: &[Vec<usize>], entry: usize) -> Shape {
    let n = succ.len();
    let mut cut = BTreeSet::new();
    loop {
        // postorder, iteratively
        let mut order = Vec::with_capacity(n);
        let mut seen = vec![false; n];
        let mut stack = vec![(entry, 0usize)];
        seen[entry] = true;
        while let Some(&mut (x, ref mut k)) = stack.last_mut() {
            let next = succ[x]
                .iter()
                .skip(*k)
                .position(|&y| !cut.contains(&(x, y)) && !seen[y]);
            match next {
                Some(p) => {
                    let y = succ[x][*k + p];
                    *k += p + 1;
                    seen[y] = true;
                    stack.push((y, 0));
                }
                None => {
                    order.push(x);
                    stack.pop();
                }
            }
        }
        order.reverse();
        let mut rpo = vec![usize::MAX; n];
        for (k, &x) in order.iter().enumerate() {
            rpo[x] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &x in &order {
            for &y in &succ[x] {
                if !cut.contains(&(x, y)) {
                    preds[y].push(x);
                }
            }
        }
        // immediate dominators (Cooper, Harvey, Kennedy)
        let mut idom = vec![usize::MAX; n];
        idom[entry] = entry;
        let mut changed = true;
        while changed {
            changed = false;
            for &x in order.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[x] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        let (mut a, mut b) = (p, new);
                        while a != b {
                            while rpo[a] > rpo[b] {
                                a = idom[a];
                            }
                            while rpo[b] > rpo[a] {
                                b = idom[b];
                            }
                        }
                        a
                    };
                }
                if idom[x] != new {
                    idom[x] = new;
                    changed = true;
                }
            }
        }
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == entry {
                return false;
            }
            b = idom[b];
        };
        // a backward edge whose target does not dominate its source makes the graph irreducible: cut it
        let mut irreducible = Vec::new();
        for &x in &order {
            for &y in &succ[x] {
                if !cut.contains(&(x, y)) && rpo[y] <= rpo[x] && !dominates(y, x) {
                    irreducible.push((x, y));
                }
            }
        }
        if !irreducible.is_empty() {
            cut.extend(irreducible);
            continue;
        }
        let mut children = vec![Vec::new(); n];
        let mut loop_header = vec![false; n];
        let mut merge = vec![false; n];
        for &x in order.iter().skip(1) {
            children[idom[x]].push(x);
        }
        for &x in &order {
            let mut forward_in = 0;
            for &p in &preds[x] {
                if rpo[p] >= rpo[x] {
                    loop_header[x] = true;
                } else {
                    forward_in += 1;
                }
            }
            merge[x] = forward_in >= 2;
        }
        return Shape {
            rpo,
            children,
            loop_header,
            merge,
            cut,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diamond_loop_and_irreducible() {
        // 0 -> 1,2 ; 1 -> 3 ; 2 -> 3 ; 3 -> 0 (loop), 3 -> 4
        let s = shape(&[vec![1, 2], vec![3], vec![3], vec![0, 4], vec![]], 0);
        assert!(s.loop_header[0] && s.merge[3] && !s.merge[1] && s.cut.is_empty());
        assert_eq!(s.children[0].len(), 3); // 1, 2 and 3 are dominated by 0 only
        // two entries into a cycle: 0 -> 1,2 ; 1 -> 2 ; 2 -> 1
        let s = shape(&[vec![1, 2], vec![2], vec![1]], 0);
        assert_eq!(s.cut.len(), 1);
        assert!(!s.loop_header[1] && !s.loop_header[2]);
    }
}
