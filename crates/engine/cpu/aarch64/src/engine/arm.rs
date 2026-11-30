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

/// What a vCPU keeps for AArch64: the interrupts are to be looked at before the next instruction; the stage's
/// blocks, the code pages it ran from lately, and the page it is running code from (which `key_at` takes instead of a
/// walk, as x86-64's does).
pub struct Own {
    pub(super) look: bool,
    pub(super) blocks: super::blocks::Blocks,
    pub(super) pages: tm_engine::stage::Pages,
    pub(super) page: tm_engine::stage::CodePage,
}

impl Default for Own {
    fn default() -> Own {
        Own {
            look: false,
            blocks: Default::default(),
            pages: Default::default(),
            page: tm_engine::stage::CodePage::NONE,
        }
    }
}

/// What is remembered of where pages are goes: the reference's walks, the stage's code pages.
pub(super) fn forget(v: &mut V) {
    v.rt.forget_walks();
    v.own.pages.forget();
    v.own.page = tm_engine::stage::CodePage::NONE;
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
            // (a TLBI by ASID drops the non-global translations of every ASID, by address that page's of every ASID:
            // more than asked, which the architecture allows)
            SysEffect::TlbFlushAll => {
                forget(v);
                v.flush(Flush::All);
                broadcast = true;
            }
            SysEffect::TlbFlushAsid(_) => {
                forget(v);
                v.flush(Flush::NonGlobal);
                broadcast = true;
            }
            SysEffect::TlbFlushPage(va) => {
                forget(v);
                v.flush(Flush::Page(*va));
                broadcast = true;
            }
            // (a new address space: the translations of global pages stay, as a TLB keeps them)
            SysEffect::AddressSpaceChanged => {
                forget(v);
                v.flush(Flush::NonGlobal);
            }
            SysEffect::TranslationChanged => {
                forget(v);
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

/// The state an exception entry and ERET read and write, from the context block (where translated code keeps it):
/// the PC, the stack pointer in use, the condition flags, DAIF.
fn state_from_ctx(rt: &mut Runtime) {
    // SAFETY: the context block is the vCPU's, in the linear memory
    unsafe {
        rt.st.pc = *rt.ctx64(ctx::PC);
        let sp = *rt.ctx64(ctx::SP);
        rt.st.set_sp(sp);
        rt.st.pstate.nzcv = rt::materialize(
            *rt.ctx32(ctx::FK),
            *rt.ctx64(ctx::FA),
            *rt.ctx64(ctx::FB),
            *rt.ctx64(ctx::FR),
        );
        rt.st.pstate.daif = *rt.ctx64(ctx::DAIF) as u32;
    }
}

/// And back.
fn state_to_ctx(rt: &mut Runtime) {
    // SAFETY: as in `state_from_ctx`
    unsafe {
        *rt.ctx64(ctx::PC) = rt.st.pc;
        *rt.ctx64(ctx::SP) = rt.st.sp();
        *rt.ctx32(ctx::FK) = rt::fk::NZCV;
        *rt.ctx64(ctx::FR) = rt.st.pstate.nzcv as u64;
        *rt.ctx64(ctx::DAIF) = rt.st.pstate.daif as u64;
        *rt.ctx64(ctx::SP_EL0) = rt.st.sp_el0;
    }
}

/// The SVC a unit left in front of (`step::SYSCALL`), when the processor's operating system is outside it: what the
/// reference does for it (the PC past it, no exclusive access open), on the context block, and the stop with its
/// syndrome. (Each went through a full turn of the dispatcher and the reference's decoding before.)
fn stop_for_system(v: &mut V, step: u32) -> Option<Exit> {
    let rt = &mut *v.rt;
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if step != tm_engine::layout::step::SYSCALL || !unsafe { &*rt.machine }.user_only() {
        return None;
    }
    // SAFETY: the context block is the vCPU's
    let pc = unsafe { *rt.ctx64(ctx::PC) };
    let word = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc).ok()?;
    let i = rt.core.mem.read_u32(word).ok()?;
    if i & 0xffe0_001f != 0xd400_0001 {
        return None;
    }
    let e = crate::exc::Exception {
        ec: crate::exc::ec::SVC64,
        iss: (i >> 5) & 0xffff,
        far: None,
    };
    // SAFETY: as above
    unsafe { *rt.ctx64(ctx::PC) = pc.wrapping_add(4) };
    rt.st.exclusive = None;
    Some(crate::user::stop(&e))
}

/// The SVC at EL0 (`step::SYSCALL`) or the ERET at EL1 (`step::SYSRET`) a unit left in front of, run on the context
/// block: the exception taken to EL1, or the return from it, as the reference does, and the short path goes on at
/// the new level. False: not here (the reference runs it).
fn switch_level(v: &mut V, step: u32) -> bool {
    let rt = &mut *v.rt;
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if unsafe { &*rt.machine }.user_only() {
        return false;
    }
    state_from_ctx(rt);
    let pc = rt.st.pc;
    if step == tm_engine::layout::step::SYSCALL {
        if rt.st.pstate.el != 0 {
            return false;
        }
        let Ok(word) = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc) else {
            return false;
        };
        let Ok(i) = rt.core.mem.read_u32(word) else {
            return false;
        };
        if i & 0xffe0_001f != 0xd400_0001 {
            return false;
        }
        let e = crate::exc::Exception {
            ec: crate::exc::ec::SVC64,
            iss: (i >> 5) & 0xffff,
            far: None,
        };
        crate::exc::take(&mut rt.st, ExcKind::Sync, pc.wrapping_add(4), Some(e));
    } else {
        if rt.st.pstate.el == 0 {
            return false;
        }
        let spsr = rt.st.sys.spsr_el1;
        let saved = (rt.st.pstate, rt.st.sp_el0, rt.st.sp_el1);
        if rt.st.set_from_spsr(spsr).is_none() {
            (rt.st.pstate, rt.st.sp_el0, rt.st.sp_el1) = saved;
            return false;
        }
        rt.st.exclusive = None;
        rt.st.pc = crate::step::branch_addr(&rt.st, rt.st.sys.elr_el1);
        // (an interrupt the return unmasks, pending: the dispatcher takes it)
        // SAFETY: as above
        if unsafe { &mut *rt.machine }.irq_pending() || unsafe { &mut *rt.machine }.fiq_pending() {
            unsafe { *rt.ctx32(ctx::ATTN) |= ATTN_CHECK };
        }
        v.own.look = true;
    }
    state_to_ctx(&mut v.rt);
    true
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
                size: t.size,
                global: t.global,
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
        rt.v_to_ctx();
        rt.fpen_to_ctx();
    }
    fn from_ctx(v: &mut V) {
        let rt = &mut *v.rt;
        rt.v_from_ctx();
        rt.fpsr_from_ctx();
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
    fn key_at(v: &mut V, va: u64) -> Option<Key> {
        let el = v.rt.st.pstate.el;
        // (the page the stage is running code from)
        if v.own.page.va == va & !0xfff && v.own.page.level == el {
            return Some(Key {
                pa: v.own.page.pa | (va & 0xfff),
                cpl: el,
            });
        }
        // (through the reference's remembered translations, forgotten whenever the translation may have changed: a
        // walk for each address the dispatcher looked up took 1% of a boot's busy time)
        let rt = &mut *v.rt;
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, va).ok()?;
        Some(Key { pa, cpl: el })
    }
    fn forget_pages(v: &mut V) {
        forget(v);
    }
    fn before(v: &mut V, machine: &mut (dyn Platform + '_), attn: u32) -> Before {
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
        // (an operating system outside the processor takes it: the run stops at the instruction)
        if machine.user_only() {
            v.rt.st.exclusive = None;
            return Some(Err(crate::user::stop(&e)));
        }
        let pc = v.rt.st.pc;
        exc::take(&mut v.rt.st, ExcKind::Sync, pc, Some(e));
        v.at_call = true;
        Some(Ok(()))
    }
    fn reference(v: &mut V, machine: &mut (dyn Platform + '_)) -> Result<(), Exit> {
        let mut flushed = false;
        let (rt, tlbi, tlbi_seen) = v.rt_and_tlbi();
        let mut effects = std::mem::take(&mut rt.fx);
        let attention = rt.ctx32(ctx::ATTN) as *const std::sync::atomic::AtomicU32;
        let ((r, at_call, straight, steps), _) = rt.with_memory(machine, |m, st| {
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
                let stop = !matches!(r, Step::Done)
                    || !straight
                    || !effects.is_empty()
                    || n >= BURST
                    || asked;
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
        match r {
            Step::Done => Ok(()),
            Step::User(e) => Err(crate::user::stop(&e)),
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

    fn stop_for_system(v: &mut V, step: u32) -> Option<Exit> {
        stop_for_system(v, step)
    }
    fn switch_level(v: &mut V, step: u32) -> bool {
        switch_level(v, step)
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
        // (a switch's jump table is read with the code, as x86-64's)
        let mut read32 = |va: u64| snap.read32(va);
        tm_engine::unit::discover(
            &A64 { el0: snap.user() },
            orig,
            more,
            &mut decode,
            leaves,
            &mut read32,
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
        e.body.len()
    }
    fn over(e: &lower::Emitted) -> bool {
        e.over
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
