//! What the dispatcher needs of AArch64: the context block from and to the architectural state, the interrupts
//! before a turn, the reference (instructions run a burst at a time), the effects of system instructions on the
//! address translation (a TLB invalidation reaches every processor), a unit's translation.

use std::sync::atomic::Ordering;

use tm_engine::dispatch::{Arch, Before, Core, Flush, Key, Mapped, Snap, TranslatingVcpu, Use};
use tm_engine::layout::{ATTN_CHECK, GLUE_BASE};
use tm_engine::shape::EntryTable;
use tm_engine::unit::{Flow, Insns};
use tm_engine::wasm::Memories;
use tm_engine_api::{Exit, PhysMem};

use super::rt::{self, NoMachine, Runtime, ctx};
use super::{A64, Unit, lower};
use crate::arch::{Activity, ArchState};
use crate::exc::{self, Kind as ExcKind};
use crate::mem::Memory;
use crate::mmu::{Access, translate};
use crate::step::{Step, SysEffect, step_checking};
use crate::sys::{self, Interrupts};
use crate::tlb::Tlb;
use crate::{Arm64, Platform};

/// The most instructions the reference runs in one turn of the dispatcher.
const BURST: u32 = 256;

type V = TranslatingVcpu<Arm>;

/// AArch64, for the dispatcher.
pub struct Arm;

/// What a vCPU keeps for AArch64: the interrupts are to be looked at before the next instruction; the first
/// stage's blocks.
#[derive(Default)]
pub struct Own {
    pub(super) look: bool,
    pub(super) blocks: super::blocks::Blocks,
}

fn is_call(i: u32) -> bool {
    i & 0xfc00_0000 == 0x9400_0000 || i & 0xffff_fc1f == 0xd63f_0000
}

fn may_branch(i: u32) -> bool {
    (i >> 26) & 0b111 == 0b101
}

/// What became of the address translation, and whether every processor must see it (a TLB invalidation), from the
/// effects of system instructions; whether the interrupts are to be looked at.
pub(super) fn apply(v: &mut V, effects: &[SysEffect]) {
    let mut broadcast = false;
    for e in effects {
        match e {
            SysEffect::TlbFlushAll | SysEffect::TlbFlushAsid(_) | SysEffect::TlbFlushPage(_) => {
                v.rt.forget_walks();
                v.flush(Flush::All);
                broadcast = true;
            }
            SysEffect::TranslationChanged => {
                v.rt.forget_walks();
                v.flush(Flush::All);
            }
            SysEffect::InterruptWindow => v.own.look = true,
            SysEffect::ModeChanged | SysEffect::CodeChanged => {}
        }
    }
    if broadcast {
        v.broadcast_tlbi();
    }
}

impl Arch for Arm {
    type Isa = Arm64;
    type Rt = Runtime;
    type Own = Own;
    type Op = ();
    type Mode = ArchState;
    type Unit = Unit;
    type Emitted = lower::Emitted;
    type Table = EntryTable;
    const PC: u64 = ctx::PC;
    const BROADCAST_TLBI: bool = true;
    // (a unit's head leaves at once when the block's attention word is set)
    const COMPILE_AHEAD: bool = true;

    fn new_rt(core: Core<Arm>, st: ArchState) -> Box<Runtime> {
        Box::new(Runtime {
            core,
            st,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Platform,
            pending: None,
            ref_tlb: Tlb::default(),
            fx: Vec::new(),
        })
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
    fn new_own(_cpus: usize) -> Own {
        Own::default()
    }
    fn mode(st: &ArchState) -> ArchState {
        st.clone()
    }
    fn level(st: &ArchState) -> u8 {
        st.pstate.el
    }
    fn user(level: u8) -> bool {
        level == 0
    }
    fn walk(mode: &ArchState, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()> {
        let a = Access {
            write: false,
            fetch: u == Use::Fetch,
            el0: user,
        };
        translate(mode, mem, va, a)
            .map(|t| Mapped {
                page: t.pa & !0xfff,
                size: 4096,
                global: false,
            })
            .map_err(|_| ())
    }
    fn walk_peek(
        mode: &ArchState,
        mem: &PhysMem,
        va: u64,
        u: Use,
        user: bool,
    ) -> Result<Mapped, ()> {
        // (the walk writes nothing: the access flag is the guest's to set)
        Self::walk(mode, mem, va, u, user)
    }
    fn translatable(st: &ArchState) -> bool {
        // (the MMU's alignment check off; at EL1 on its own stack pointer)
        st.sys.sctlr_el1 & 2 == 0 && (st.pstate.el == 0 || st.pstate.spsel)
    }

    fn to_ctx(v: &mut V) {
        let rt = &mut *v.rt;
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
            *rt.ctx32(ctx::EXC) = 0;
            *rt.ctx32(ctx::STEP) = 0;
            *rt.ctx32(ctx::DEPTH) = 0;
            *rt.ctx32(ctx::CALLT) = 0;
            *rt.ctx32(ctx::JSLOT) = 0;
            *rt.ctx32(ctx::WHY) = 0;
        }
    }
    fn from_ctx(v: &mut V) {
        let rt = &mut *v.rt;
        unsafe {
            for r in 0..31 {
                rt.st.x[r] = *rt.ctx64(ctx::X + 8 * r as u64);
            }
            let sp = *rt.ctx64(ctx::SP);
            rt.st.set_sp(sp);
            let pc = *rt.ctx64(ctx::PC);
            rt.st.pc = crate::step::branch_addr(&rt.st, pc);
            rt.st.pstate.nzcv = rt::materialize(
                *rt.ctx32(ctx::FK),
                *rt.ctx64(ctx::FA),
                *rt.ctx64(ctx::FB),
                *rt.ctx64(ctx::FR),
            );
        }
    }
    fn key_at(v: &V, va: u64) -> Option<Key> {
        let st = &v.rt.st;
        let el = st.pstate.el;
        let a = Access {
            write: false,
            fetch: true,
            el0: el == 0,
        };
        let t = translate(st, &v.rt.mem, va, a).ok()?;
        Some(Key { pa: t.pa, cpl: el })
    }
    fn forget_pages(v: &mut V) {
        v.rt.forget_walks();
    }
    fn before(v: &mut V, machine: &mut (dyn Platform + '_), attn: u32) -> Before {
        // (an operating system outside the processor: an exception taken to EL1 is its)
        if machine.user_only()
            && let Some(e) = crate::user::stop(&mut v.rt.st)
        {
            return Before::Exit(e);
        }
        if attn & ATTN_CHECK != 0 {
            v.own.look = true;
        }
        match v.rt.st.activity {
            Activity::Off => return Before::Exit(Exit::Halted),
            Activity::WaitForInterrupt => v.own.look = true,
            Activity::Running => {}
        }
        if std::mem::take(&mut v.own.look) {
            let (r, _) = v.rt.with_memory(machine, |m, st| sys::interrupts(st, m));
            match r {
                Interrupts::Wait => {
                    v.own.look = true;
                    return Before::Exit(Exit::Halted);
                }
                Interrupts::Taken => {
                    // (the handler is the entry of a function)
                    v.at_call = true;
                    return Before::Again;
                }
                Interrupts::Run => {}
            }
        }
        Before::Run
    }
    fn enter(v: &mut V, machine: &mut (dyn Platform + '_)) {
        v.rt.machine =
            unsafe { std::mem::transmute::<&mut dyn Platform, *mut dyn Platform>(machine) };
        let p: *mut Runtime = &mut *v.rt;
        rt::CURRENT.with(|c| c.set(p));
    }
    fn leave(v: &mut V) {
        rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
        v.rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Platform;
    }
    fn deliver_pending(v: &mut V, machine: &mut (dyn Platform + '_)) -> Option<Result<(), Exit>> {
        let e = v.rt.pending.take()?;
        let pc = v.rt.st.pc;
        exc::take(&mut v.rt.st, ExcKind::Sync, pc, Some(e));
        v.at_call = true;
        if machine.user_only()
            && let Some(e) = crate::user::stop(&mut v.rt.st)
        {
            return Some(Err(e));
        }
        Some(Ok(()))
    }
    fn reference(v: &mut V, machine: &mut (dyn Platform + '_)) -> Result<(), Exit> {
        let mut flushed = false;
        let (rt, tlbi, tlbi_seen) = v.rt_and_tlbi();
        let mut effects = std::mem::take(&mut rt.fx);
        let attention = rt.ctx32(ctx::ATTN) as *const std::sync::atomic::AtomicU32;
        let user_only = machine.user_only();
        let ((r, at_call, straight, steps), _) = rt.with_memory(machine, |m, st| {
            let el = st.pstate.el;
            let mut n = 0u32;
            loop {
                // (an invalidation another processor ran is seen before this one's next instruction)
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
                // SAFETY: the word is in the linear memory, which outlives every vCPU
                let asked = unsafe { &*attention }.load(Ordering::Relaxed) != 0;
                // (the level changed: an exception, which an operating system outside the processor takes)
                let stop = !matches!(r, Step::Done)
                    || !straight
                    || !effects.is_empty()
                    || n >= BURST
                    || asked
                    || st.pstate.el != el;
                if stop {
                    break (r, call, straight && effects.is_empty(), n);
                }
            }
        });
        if flushed {
            v.flush(Flush::All);
        }
        apply(v, &effects);
        effects.clear();
        v.rt.fx = effects;
        v.at_call = at_call;
        v.straight = straight;
        v.stats.interpreted += steps as u64;
        if user_only && let Some(e) = crate::user::stop(&mut v.rt.st) {
            return Err(e);
        }
        match r {
            Step::Done => Ok(()),
            Step::Waiting | Step::Off => Err(Exit::Halted),
            Step::Unsupported(what) => Err(Exit::Unsupported {
                pc: v.rt.st.pc,
                what,
            }),
        }
    }
    fn run_untranslated(
        v: &mut V,
        machine: &mut (dyn Platform + '_),
        fresh: bool,
    ) -> (u32, bool, bool, Result<(), Exit>) {
        super::blocks::run(v, machine, fresh)
    }

    fn discover(
        snap: &Snap<Arm>,
        orig: u64,
        more: &[u64],
        leaves: &dyn Fn(u64) -> bool,
    ) -> Option<Unit> {
        let mut decode = |va: u64| -> Option<u32> {
            if va & 3 != 0 {
                return None;
            }
            let mut b = [0u8; 4];
            let (n, pa, second) = snap.code(va, &mut b)?;
            if n < 4 {
                return None;
            }
            snap.took(va, 4, pa, second)?;
            Some(u32::from_le_bytes(b))
        };
        tm_engine::unit::discover(
            &A64 { el0: snap.user() },
            orig,
            more,
            &mut decode,
            leaves,
            &mut |_| None,
        )
    }
    fn facts(u: &Unit) -> (Vec<u64>, u64, u64, u32) {
        (u.entries.clone(), u.lo, u.hi, u.insns as u32)
    }
    fn callees(u: &Unit) -> (Vec<u64>, std::collections::HashSet<u64>) {
        // (the instructions' flow does not depend on the level for calls and branches)
        let set = A64 { el0: false };
        let mut callees: Vec<u64> = Vec::new();
        let mut calls: std::collections::HashSet<u64> = Default::default();
        for b in &u.blocks {
            for (a, i) in &b.insns {
                match set.flow(*a, i) {
                    Flow::Call(Some(t)) => {
                        calls.insert(t);
                        callees.push(t);
                    }
                    Flow::Branch(t) | Flow::CondBranch(t) if !u.index.contains_key(&t) => {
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
    fn lower(
        u: &mut Unit,
        _snap: &Snap<Arm>,
        level: u8,
        slot: u32,
        tbase: u32,
        _cbase: u64,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        _op_index: &mut dyn FnMut(()) -> u32,
        guest64: bool,
    ) -> (lower::Emitted, Option<(EntryTable, Vec<(u32, u32)>)>) {
        lower::settle_entries(u, level == 0);
        let table = u
            .has_indirect_jump
            .then(|| EntryTable::plan(&u.entries, u.lo));
        let out = lower::emit(
            u,
            level == 0,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            slot_for,
            guest64,
        );
        (out, table)
    }
    fn size(e: &lower::Emitted) -> usize {
        e.code.code.len()
    }
    fn over(_e: &lower::Emitted) -> bool {
        false
    }
    fn module(fns: &[&lower::Emitted], m: Memories) -> Vec<u8> {
        lower::module(fns, m)
    }
    fn glue_modules(m: Memories) -> Vec<(u32, Vec<u8>)> {
        vec![(GLUE_BASE as u32, tm_engine::wasm::enter_module(m))]
    }
    fn runtime() -> Vec<tm_engine::host::RtFn> {
        rt::runtime()
    }
}
