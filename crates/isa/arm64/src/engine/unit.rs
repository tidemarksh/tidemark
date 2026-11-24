//! arm64 as the search for a function's code sees it ([`tm_engine::unit`]): instructions are 4 bytes; what each does
//! comes from [`super::probe`].

pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

use super::probe::{Kind, probe};

pub type Unit = tm_engine::unit::Unit<u32>;
pub type Block = tm_engine::unit::Block<u32>;

/// ERET: the end of a path (what follows it is not reached from it).
const ERET: u32 = 0xd69f_03e0;

/// arm64's instructions, at EL0 or EL1 (which decides what is translated).
pub struct A64 {
    pub el0: bool,
}

impl Insns for A64 {
    type Insn = u32;
    fn next(&self, at: u64, _i: &u32) -> u64 {
        at.wrapping_add(4)
    }
    fn flow(&self, at: u64, i: &u32) -> Flow {
        match probe(*i, at, self.el0).kind {
            Kind::Next => Flow::Next,
            Kind::Call(t) => Flow::Call(Some(t)),
            Kind::CallInd => Flow::Call(None),
            Kind::Branch(t) => Flow::Branch(t),
            Kind::CondBranch(t) => Flow::CondBranch(t),
            Kind::Jump => Flow::Jump,
            Kind::Ret | Kind::Undefined => Flow::End,
            Kind::Other => Flow::Reference {
                falls_through: *i != ERET,
            },
        }
    }
    /// a zero word (UDF #0)
    fn is_padding(&self, i: &u32) -> bool {
        *i == 0
    }
}

/// Follow the code reachable from `entry` and from `more` (see [`tm_engine::unit::discover`]). No jump table is
/// read yet.
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<u32>,
    leaves: &dyn Fn(u64) -> bool,
    el0: bool,
) -> Option<Unit> {
    tm_engine::unit::discover(&A64 { el0 }, entry, more, decode, leaves, &mut |_| None)
}

/// The blocks control can go to from block `b` (see [`tm_engine::unit::successors`]).
pub fn successors(u: &Unit, b: usize, el0: bool) -> Vec<usize> {
    tm_engine::unit::successors(&A64 { el0 }, u, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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
        assert_eq!(successors(&u, 0, false), vec![1]);
        assert_eq!(successors(&u, 1, false), vec![2]);
        assert_eq!(successors(&u, 2, false), vec![1, 3]);
        assert!(successors(&u, 3, false).is_empty());
    }
}
