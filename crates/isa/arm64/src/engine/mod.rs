//! The engines for arm64: what is arm64's in the shared translating engine ([`tm_engine::dispatch`]: [`Translating`],
//! and the search for a function's code, [`A64`]) and in the shared interpreting one ([`tm_engine::interp`]:
//! [`Interpreting`]). Code that has not run often enough, and the instructions units leave to the reference (system
//! instructions, floating point and SIMD for now), run by the reference meaning (`crate::step`) on the reference's
//! remembered translations ([`crate::tlb`]). A TLBI reaches every processor without an interrupt (the architecture
//! broadcasts it).

pub mod lower;
pub mod rt;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tm_engine::dispatch::{Before, Reference, Said, Target};
use tm_engine::interp::{Interpret, Slice};
use tm_engine::rt::Core;
use tm_engine::shape::EntryTable;
use tm_engine::world::World;
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState};
use crate::exc::{self, Kind as ExcKind};
use crate::mem::Memory;
use crate::mmu::{Access, translate};
use crate::probe::{Kind, probe};
use crate::step::{Step, SysEffect, step_checking};
use crate::sys::{self, Interrupts};
use crate::tlb::{self, Tlb};
use crate::{Arm64, Platform};
use rt::{NoMachine, Runtime, ctx};

pub use tm_engine::dispatch::{HOT, Stats};
pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

/// The translating engine for arm64.
pub type FnEngine = tm_engine::dispatch::FnEngine<Translating>;
pub type FnVcpu = tm_engine::dispatch::FnVcpu<Translating>;

/// Most instructions the reference runs in a row while they go straight on.
const BURST: u32 = 256;

/// arm64, as the translating engine sees it.
pub struct Translating;

fn fetch_access(st: &ArchState) -> Access {
    Access {
        write: false,
        fetch: true,
        el0: st.pstate.el == 0,
    }
}

/// Whether `i` is BL or BLR (the next address is where the callee returns: an entry of the function).
fn is_call(i: u32) -> bool {
    i & 0xfc00_0000 == 0x9400_0000 || i & 0xffff_fc1f == 0xd63f_0000
}

/// Whether `i` may go anywhere but to the next instruction (branches, exception generation, system instructions).
fn may_branch(i: u32) -> bool {
    (i >> 26) & 0b111 == 0b101
}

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
            SysEffect::TranslationChanged => Said::Flush {
                page: None,
                broadcast: false,
            },
            SysEffect::InterruptWindow => Said::Look,
            SysEffect::ModeChanged | SysEffect::CodeChanged => continue,
        });
    }
}

impl Target for Translating {
    type Isa = Arm64;
    type Op = ();
    type Set = A64;
    type Rt = Runtime;
    const NAME: &'static str = "arm64-fn";
    const PC: u64 = ctx::PC;
    const PC_SHIFT: u32 = 2;
    const MAX_INSN: usize = 4;
    const BROADCAST_TLBI: bool = true;

    fn new_rt(core: Core<()>, state: ArchState) -> Runtime {
        Runtime {
            core,
            st: state,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Platform,
            pending: None,
            ref_tlb: Tlb::default(),
            fx: Vec::new(),
        }
    }
    fn state(rt: &Runtime) -> &ArchState {
        &rt.st
    }
    fn state_mut(rt: &mut Runtime) -> &mut ArchState {
        &mut rt.st
    }
    fn pc(st: &ArchState) -> u64 {
        st.pc
    }
    fn level(st: &ArchState) -> u8 {
        st.pstate.el
    }
    fn user(level: u8) -> bool {
        level == 0
    }
    fn set(level: u8) -> A64 {
        A64 { el0: level == 0 }
    }
    fn code_pa(rt: &mut Runtime, va: u64) -> Option<u64> {
        rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, va).ok()
    }
    fn walk_code(rt: &Runtime, va: u64) -> Option<u64> {
        translate(&rt.st, &rt.mem, va, fetch_access(&rt.st))
            .ok()
            .map(|t| t.pa)
    }
    fn walk_data(rt: &Runtime, va: u64) -> Option<u64> {
        let a = Access {
            write: false,
            fetch: false,
            el0: rt.st.pstate.el == 0,
        };
        translate(&rt.st, &rt.mem, va, a).ok().map(|t| t.pa)
    }
    fn decode(bytes: &[u8], va: u64) -> Option<u32> {
        if va & 3 != 0 || bytes.len() < 4 {
            return None;
        }
        Some(u32::from_le_bytes(bytes[..4].try_into().unwrap()))
    }
    fn settle_entries(unit: &mut Unit, level: u8) {
        lower::settle_entries(unit, level == 0);
    }
    fn emit(
        unit: &mut Unit,
        level: u8,
        slot: u32,
        tbase: u32,
        table: Option<EntryTable>,
        shared_memory: bool,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        _world: &World<()>,
    ) -> Vec<u8> {
        lower::emit(
            unit,
            level == 0,
            slot,
            tbase,
            table,
            shared_memory,
            slot_for,
        )
    }

    fn runtime() -> Vec<tm_engine::host::RtFn> {
        use rt::*;
        let addrs: [*const (); 13] = [
            rta_load as *const (),
            rta_store as *const (),
            rta_flags as *const (),
            rta_slot as *const (),
            rta_ldx as *const (),
            rta_stx as *const (),
            rta_clrex as *const (),
            rta_mulh as *const (),
            rta_dczva as *const (),
            rta_mrs as *const (),
            rta_daif as *const (),
            rta_fp as *const (),
            rta_msr as *const (),
        ];
        lower::RT_IMPORTS
            .iter()
            .zip(addrs)
            .map(|(&(name, params, results), addr)| tm_engine::host::RtFn {
                name,
                params,
                results,
                addr,
            })
            .collect()
    }

    fn to_ctx(rt: &mut Runtime) {
        let st = &rt.st;
        unsafe {
            for (r, x) in st.x.iter().enumerate() {
                *rt.ctx64(ctx::X + 8 * r as u64) = *x;
            }
            *rt.ctx64(ctx::SP) = st.sp();
            *rt.ctx64(ctx::PC) = st.pc;
            *rt.ctx32(ctx::FK) = rt::fk::NZCV;
            *rt.ctx64(ctx::FR) = st.pstate.nzcv as u64;
            *rt.ctx64(ctx::SP_EL0) = st.sp_el0;
            *rt.ctx64(ctx::TPIDR_EL0) = st.sys.tpidr_el0;
            *rt.ctx64(ctx::TPIDRRO_EL0) = st.sys.tpidrro_el0;
            *rt.ctx64(ctx::TPIDR_EL1) = st.sys.tpidr_el1;
            *rt.ctx64(ctx::DAIF) = st.pstate.daif as u64;
        }
    }

    fn from_ctx(rt: &mut Runtime) {
        unsafe {
            for r in 0..31 {
                rt.st.x[r] = *rt.ctx64(ctx::X + 8 * r as u64);
            }
            let sp = *rt.ctx64(ctx::SP);
            rt.st.set_sp(sp);
            let pc = *rt.ctx64(ctx::PC);
            // (a computed target is taken as the PC takes it: with top-byte-ignore, the tag goes)
            rt.st.pc = crate::step::branch_addr(&rt.st, pc);
            rt.st.pstate.nzcv = rt::materialize(
                *rt.ctx32(ctx::FK),
                *rt.ctx64(ctx::FA),
                *rt.ctx64(ctx::FB),
                *rt.ctx64(ctx::FR),
            );
        }
    }

    /// Not while SCTLR_EL1.A asks every access to be aligned (translated code does not check); at EL1 only with
    /// SP_EL1 in use, as Linux runs, where reading SP_EL0 is allowed.
    fn translatable(st: &ArchState) -> bool {
        st.sys.sctlr_el1 & 2 == 0 && (st.pstate.el == 0 || st.pstate.spsel)
    }

    fn enter(rt: &mut Runtime, machine: &mut (dyn Platform + '_)) {
        rt.machine =
            unsafe { std::mem::transmute::<&mut dyn Platform, *mut dyn Platform>(machine) };
        rt::CURRENT.with(|c| c.set(rt));
    }
    fn leave(rt: &mut Runtime) {
        rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
        rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Platform;
    }

    fn flush(rt: &mut Runtime, _page: Option<u64>) {
        rt.flush_translations();
    }

    fn before(
        rt: &mut Runtime,
        machine: &mut (dyn Platform + '_),
        look: &mut bool,
        _said: &mut Vec<Said>,
    ) -> Before {
        match rt.st.activity {
            Activity::Off => return Before::Exit(Exit::Halted),
            Activity::WaitForInterrupt => *look = true,
            Activity::Running => {}
        }
        if std::mem::take(look) {
            let (r, _) = rt.with_memory(machine, |m, st| sys::interrupts(st, m));
            match r {
                Interrupts::Wait => {
                    *look = true;
                    return Before::Exit(Exit::Halted);
                }
                Interrupts::Taken => return Before::Again,
                Interrupts::Run => {}
            }
        }
        Before::Run
    }

    fn deliver_pending(
        rt: &mut Runtime,
        _machine: &mut (dyn Platform + '_),
        _said: &mut Vec<Said>,
    ) -> Option<Result<(), Exit>> {
        let e = rt.pending.take()?;
        let pc = rt.st.pc;
        exc::take(&mut rt.st, ExcKind::Sync, pc, Some(e));
        Some(Ok(()))
    }

    /// The instruction at the PC, and the next while they go straight on.
    fn reference(
        rt: &mut Runtime,
        machine: &mut (dyn Platform + '_),
        out: &mut Vec<Said>,
        attention: &AtomicU32,
        (tlbi, tlbi_seen): (&AtomicU64, &mut u64),
    ) -> Reference {
        let mut flushed = false;
        let mut effects = std::mem::take(&mut rt.fx);
        let ((r, at_call, straight, steps), _) = rt.with_memory(machine, |m, st| {
            let mut n = 0u32;
            loop {
                // another processor's TLBI: before this instruction, the translations are forgotten
                let g = tlbi.load(Ordering::Acquire);
                if g != *tlbi_seen {
                    *tlbi_seen = g;
                    m.tlb.flush();
                    flushed = true;
                }
                let word = m.fetch(st, st.pc).ok();
                let r = step_checking(st, m, &mut effects, n > 0 && n.is_multiple_of(64));
                n += 1;
                let call = word.is_some_and(is_call);
                let straight = word.is_some_and(|i| !may_branch(i));
                let stop = !matches!(r, Step::Done)
                    || !straight
                    || !effects.is_empty()
                    || n >= BURST
                    || attention.load(Ordering::Relaxed) != 0;
                if stop {
                    break (r, call, straight && effects.is_empty(), n);
                }
            }
        });
        said(&effects, out);
        effects.clear();
        rt.fx = effects;
        let result = match r {
            Step::Done => Ok(()),
            Step::Waiting | Step::Off => Err(Exit::Halted),
            Step::Unsupported(what) => Err(Exit::Unsupported {
                rip: rt.st.pc,
                what,
            }),
        };
        Reference {
            result,
            at_call,
            straight,
            steps,
            flushed,
        }
    }

    /// The encoding with Rt and Rn cleared: the operation, not its registers.
    fn left_key(rt: &mut Runtime) -> Option<u32> {
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, rt.st.pc).ok()?;
        rt.mem.read_u32(pa).ok().map(|i| i & !0x3ff)
    }
}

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

/// The interpreting engine for arm64.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// arm64, as the interpreting engine sees it.
pub struct Interpreting;

/// What an arm64 vCPU keeps for the interpreter.
#[derive(Default)]
pub struct InterpOwn {
    tlb: Tlb,
    fx: Vec<SysEffect>,
}

impl Interpret for Interpreting {
    type Isa = Arm64;
    type Own = InterpOwn;
    const NAME: &'static str = "arm64-interp";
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
                Step::Unsupported(what) => return Err(Exit::Unsupported { rip: st.pc, what }),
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
