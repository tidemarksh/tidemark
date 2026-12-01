//! The engines for AArch64: what is AArch64's in the shared translating engine ([`tm_engine::dispatch`]: [`Arm`],
//! and the search for a function's code, [`A64`]) and in the shared interpreting one ([`tm_engine::interp`]:
//! [`Interpreting`]). Code that has not run often enough, and the instructions units leave to the reference (system
//! instructions, floating point and SIMD for now), run by the reference meaning (`crate::step`) on the reference's
//! remembered translations ([`crate::tlb`]). A TLBI reaches every processor without an interrupt (the architecture
//! broadcasts it).

mod arm;
mod blocks;
pub mod fast;
/// Scalar floating-point arithmetic in wasm (`tm_engine::fpa`), with FPSR's flags: Arm decides tininess before
/// rounding.
pub mod fpa {
    pub use tm_engine::fpa::*;

    /// FPSR's cumulative flags (the forms raise these two).
    pub const UFC: i32 = 8;
    pub const IXC: i32 = 16;
    pub const RULES: Rules = Rules {
        inexact: IXC,
        underflow: UFC,
        tiny_after_rounding: false,
    };
}
pub mod glue;
pub mod lower;
pub mod rt;
mod switch;
pub mod vec;

use tm_engine::interp::Said;
use tm_engine::interp::{Interpret, Slice};
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState};
use crate::probe::{Kind, probe};
use crate::step::{Step, SysEffect, step_checking};
use crate::tlb::{self, Tlb};
use crate::{Arm64, Platform};

pub use arm::Arm;
pub use tm_engine::dispatch::HOT;
pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

/// What the system semantics said, as the engines take it.
pub(crate) fn said(effects: &[SysEffect], out: &mut Vec<Said>) {
    for e in effects {
        out.push(match e {
            // (a TLBI: every processor must have seen it)
            SysEffect::TlbFlushAll | SysEffect::TlbFlushAsid(_) | SysEffect::TlbFlushPage(_) => {
                Said::Flush {
                    page: None,
                    broadcast: true,
                }
            }
            SysEffect::TranslationChanged | SysEffect::AddressSpaceChanged => Said::Flush {
                page: None,
                broadcast: false,
            },
            SysEffect::InterruptWindow => Said::Look,
            SysEffect::ModeChanged | SysEffect::CodeChanged => continue,
        });
    }
}

pub type Unit = tm_engine::unit::Unit<u32>;
pub type Block = tm_engine::unit::Block<u32>;

/// ERET: the end of a path (what follows it is not reached from it).
pub(super) const ERET: u32 = 0xd69f_03e0;

/// AArch64's instructions, at EL0 or EL1 (which decides what is translated).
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
    fn jump_table(
        &self,
        insns: &std::collections::BTreeMap<u64, u32>,
        at: u64,
        jump: &u32,
        entry: u64,
        read32: &mut dyn FnMut(u64) -> Option<u32>,
    ) -> Vec<u64> {
        switch::jump_table(insns, at, *jump, entry, read32)
    }
}

/// Follow the code reachable from `entry` and from `more` (see [`tm_engine::unit::discover`]); `read32` reads the
/// guest's memory for the jump tables of `switch`es.
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<u32>,
    leaves: &dyn Fn(u64) -> bool,
    el0: bool,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
    ran: &dyn Fn(u64) -> bool,
) -> Option<Unit> {
    tm_engine::unit::discover(&A64 { el0 }, entry, more, decode, leaves, read32, ran)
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
        let u = discover(
            0x1000,
            &[],
            &mut decode,
            &leaves,
            false,
            &mut |_| None,
            &|_| true,
        )
        .unwrap();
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

/// The interpreting engine for AArch64.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// AArch64, as the interpreting engine sees it.
pub struct Interpreting;

/// What an AArch64 vCPU keeps for the interpreter.
#[derive(Default)]
pub struct InterpOwn {
    tlb: Tlb,
    fx: Vec<SysEffect>,
}

impl Interpret for Interpreting {
    type Isa = Arm64;
    type Own = InterpOwn;
    const NAME: &'static str = "interp";
    const BROADCAST_TLBI: bool = true;

    fn at(st: &ArchState) -> u64 {
        st.pc
    }
    fn forget(own: &mut InterpOwn) {
        own.tlb.flush();
    }
    fn run(
        st: &mut ArchState,
        own: &mut InterpOwn,
        mem: &PhysMem,
        machine: &mut (dyn Platform + '_),
        slice: &mut Slice<'_>,
    ) -> Result<(), Exit> {
        if st.activity == Activity::Off {
            return Err(Exit::Halted);
        }
        let InterpOwn { tlb, fx } = own;
        let mut wm = tlb::TlbMem {
            mem,
            platform: machine,
            tlb,
            written: None,
        };
        while let Some(go) = slice.next() {
            if go.forget {
                wm.tlb.flush();
            }
            match step_checking(st, &mut wm, fx, go.look) {
                Step::Done => {}
                Step::Waiting | Step::Off => return Err(Exit::Halted),
                Step::Unsupported(what) => return Err(Exit::Unsupported { pc: st.pc, what }),
                Step::User(e) => return Err(crate::user::stop(&e)),
            }
            if !fx.is_empty() {
                said(fx, slice.said());
                fx.clear();
            }
            if slice.done() {
                wm.tlb.flush();
            }
        }
        Ok(())
    }
}
