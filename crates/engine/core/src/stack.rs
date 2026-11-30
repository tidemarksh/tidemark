//! The stack plan of a unit, for every instruction set: for a unit whose every change of the stack pointer is by a
//! constant, the stack pointer at each instruction relative to its value at the function's entry, the lowest and
//! highest offsets the unit reaches through it and a constant, and how far below and above the stack pointer of any
//! of its entries those lie. The unit's function then checks once, as it begins, that the stack's page covers that
//! window (the prologue, `flow::Lowering::prologue`), and makes the accesses inside it without looking each up. What
//! each instruction does to the stack pointer is the instruction set's ([`StackUse`]).

use std::collections::{HashMap, HashSet};

use crate::unit::{Flow, Insns, Unit, successors};

/// What an instruction does with the stack pointer.
#[derive(Clone, Debug, Default)]
pub struct StackUse {
    /// the bytes it reaches through the stack pointer and a constant, relative to the stack pointer before it
    pub spans: Vec<(i64, i64)>,
    pub change: Change,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Change {
    /// the stack pointer stays
    #[default]
    None,
    /// it changes by a constant
    By(i64),
    /// the function returns: nothing after it in the block is reached from it
    Ends,
    /// it changes otherwise: the unit has no plan
    Refuse,
}

/// A unit's stack plan.
#[derive(Clone, Debug)]
pub struct Plan {
    /// per instruction address, the stack pointer minus the function's at its entry
    pub offs: HashMap<u64, i64>,
    /// the lowest and highest offsets (from the function's stack pointer at entry) the unit reaches through it and a
    /// constant
    pub lo: i64,
    pub hi: i64,
    /// how far below and above the stack pointer of any of its entries those lie
    pub below: i64,
    pub above: i64,
    /// the edges (from block, to address) that arrive at another depth than planned
    pub off: HashSet<(usize, u64)>,
}

/// The plan of `unit`, if it has one. `uses(at, insn)`: what the instruction does with the stack pointer;
/// `call_push`: the bytes a call puts below the stack pointer (x86-64's return address; none where the return address
/// is in a register).
pub fn plan<S: Insns>(
    set: &S,
    unit: &Unit<S::Insn>,
    uses: &dyn Fn(u64, &S::Insn) -> StackUse,
    call_push: i64,
) -> Option<Plan> {
    let n = unit.blocks.len();
    let mut at: Vec<Option<i64>> = vec![None; n];
    let mut offs = HashMap::new();
    let (mut lo, mut hi) = (0i64, call_push.max(0));
    let mut jumps_out: Option<i64> = None;
    let mut work = vec![*unit.index.get(&unit.entry)?];
    at[work[0]] = Some(0);
    // A way that reaches a block at another depth than the block was planned at does not refuse the unit:
    // it is an edge off the plan (taking it ends the unchecked mode for the activation). The way on after a call is
    // looked at last (after a call that never returns, what follows is reached at whatever depth).
    let mut off: HashSet<(usize, u64)> = Default::default();
    let mut late: Vec<(usize, i64, usize)> = Vec::new();
    loop {
        loop {
            let b = match work.pop() {
                Some(b) => b,
                None => {
                    let Some((t, cur, from)) = late.pop() else {
                        break;
                    };
                    match at[t] {
                        None => {
                            at[t] = Some(cur);
                            t
                        }
                        Some(o) => {
                            if o != cur {
                                off.insert((from, unit.blocks[t].start));
                            }
                            continue;
                        }
                    }
                }
            };
            let mut cur = at[b].unwrap();
            let blk = &unit.blocks[b];
            let mut ended = false;
            for (a, i) in &blk.insns {
                offs.insert(*a, cur);
                let flow = set.flow(*a, i);
                if matches!(flow, Flow::Reference { .. }) {
                    ended = true;
                    break;
                }
                let u = uses(*a, i);
                if u.change == Change::Refuse {
                    return None;
                }
                let mut span = |x: i64, y: i64| {
                    lo = lo.min(x);
                    hi = hi.max(y);
                };
                for (x, y) in &u.spans {
                    span(cur + x, cur + y);
                }
                // (a call puts its return address below the stack pointer, or nothing; the stack pointer is where it
                // was when the callee returns)
                if matches!(flow, Flow::Call(_)) {
                    span(cur - call_push, cur);
                    continue;
                }
                match u.change {
                    Change::Ends => {
                        ended = true;
                        break;
                    }
                    Change::By(inc) => {
                        span(cur.min(cur + inc), cur.max(cur + inc));
                        cur += inc;
                    }
                    _ => span(cur, cur),
                }
            }
            if ended {
                continue;
            }
            let (la, last) = blk.insns.last()?;
            let flow = set.flow(*la, last);
            if matches!(flow, Flow::Jump) {
                if jumps_out.is_some_and(|o| o != cur) {
                    return None;
                }
                jumps_out = Some(cur);
            }
            let after_call = matches!(flow, Flow::Call(_));
            for t in successors(set, unit, b) {
                if after_call {
                    late.push((t, cur, b));
                    continue;
                }
                match at[t] {
                    None => {
                        at[t] = Some(cur);
                        work.push(t);
                    }
                    Some(o) if o != cur => {
                        off.insert((b, unit.blocks[t].start));
                    }
                    _ => {}
                }
            }
        }
        // entries nothing leads to but an indirect jump: at the offset the indirect jumps of the unit leave with
        let mut more = false;
        for e in &unit.entries {
            let t = unit.index[e];
            if at[t].is_none() {
                at[t] = Some(jumps_out?);
                work.push(t);
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    // (Measured 2026-11-16 on x86-64: giving a plan to the units where two ways reach a block at different depths, with
    // the unchecked mode ended on the later way's edge, made the second run 0.4 to 3.3 s longer in three pairs of
    // three; the evaluation loop is one of them. Such a unit has no plan.)
    if !off.is_empty() {
        return None;
    }
    let ent: Vec<i64> = unit
        .entries
        .iter()
        .map(|e| at[unit.index[e]].unwrap())
        .collect();
    let below = ent.iter().max().unwrap() - lo;
    let above = hi - ent.iter().min().unwrap();
    if below + above > 2048 || below < 0 || above < 0 || below + above <= 0 {
        return None;
    }
    Some(Plan {
        offs,
        lo,
        hi,
        below,
        above,
        off,
    })
}

/// For a unit that has a stack plan: per entry, whether it was planned at another depth of the stack than the one
/// the unit's indirect jumps leave with (every entry, if no such depth is known).
pub fn entries_off_plan<S: Insns>(set: &S, unit: &Unit<S::Insn>, plan: &Plan) -> Vec<bool> {
    let mut out_at: Option<i64> = None;
    for b in &unit.blocks {
        let Some((la, l)) = b.insns.last() else {
            continue;
        };
        if !matches!(set.flow(*la, l), Flow::Jump)
            || b.insns
                .iter()
                .any(|(a, i)| matches!(set.flow(*a, i), Flow::Reference { .. } | Flow::End))
        {
            continue;
        }
        if let Some(&o) = plan.offs.get(la) {
            out_at = Some(o);
        }
    }
    unit.entries
        .iter()
        .map(|e| out_at.is_none() || plan.offs.get(e).copied() != out_at)
        .collect()
}
