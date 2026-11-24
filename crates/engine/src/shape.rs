//! The structuring of a unit's control flow for wasm, which has only structured control flow (blocks, loops,
//! branches to their ends or heads), and the table that finds a unit's entry by address. Neither depends on the
//! instruction set: a unit is a graph of blocks, given as each block's successors.

use std::collections::BTreeSet;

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

/// The shape of a table in linear memory (each vCPU has its own, at an offset kept in the unit's verification cell)
/// that maps the offset of an entry (its address minus the unit's lowest) to the entry's index: cells of
/// (offset: u32, index: u32); an offset is in the first free cell at or after `(offset * multiplier) >> shift`
/// (32-bit arithmetic, wrapping around at `mask`). An empty cell has offset `u32::MAX`; at least half are empty.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EntryTable {
    pub multiplier: u32,
    pub shift: u32,
    pub mask: u32,
}

impl EntryTable {
    pub fn plan(entries: &[u64], lo: u64) -> (EntryTable, Vec<(u32, u32)>) {
        let bits = (2 * entries.len().max(1))
            .next_power_of_two()
            .trailing_zeros()
            .max(1);
        let t = EntryTable {
            multiplier: 0x9e37_79b1,
            shift: 32 - bits,
            mask: (1 << bits) - 1,
        };
        let mut cells = vec![(u32::MAX, 0u32); 1 << bits];
        for (k, e) in entries.iter().enumerate() {
            let off = (e - lo) as u32;
            let mut h = off.wrapping_mul(t.multiplier) >> t.shift;
            while cells[h as usize].0 != u32::MAX {
                h = (h + 1) & t.mask;
            }
            cells[h as usize] = (off, k as u32);
        }
        (t, cells)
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
