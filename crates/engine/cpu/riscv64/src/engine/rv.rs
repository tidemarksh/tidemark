//! What the dispatcher needs of RISC-V: the context block from and to the architectural state, the interrupts
//! before a turn, the reference (instructions run a burst at a time), the effects of system instructions on the
//! address translation (SFENCE.VMA is the hart's own; SBI's remote fences reach every hart), a unit's translation.

use std::sync::atomic::Ordering;

use tm_engine::dispatch::{Arch, Before, Core, Flush, Key, Mapped, Snap, TranslatingVcpu, Use};
use tm_engine::layout::ATTN_CHECK;
use tm_engine::shape::EntryTable;
use tm_engine::wasm::Memories;
use tm_engine_api::{Exit, PhysMem};

use super::rt::{self, NoMachine, Runtime, ctx};
use super::{RvCode, Unit, decode, lower};
use crate::arch::{Activity, ArchState, level};
use crate::exc::{self, Exception, cause};
use crate::mem::Memory;
use crate::mmu::{Access, translate};
use crate::step::{Step, SysEffect, step_checking};
use crate::sys::{self, Interrupts};
use crate::tlb::Tlb;
use crate::{Platform, Riscv64};

/// The most instructions the reference runs in one turn of the dispatcher.
const BURST: u32 = 256;

type V = TranslatingVcpu<Rv>;

/// RISC-V, for the dispatcher.
pub struct Rv;

/// What a vCPU keeps for RISC-V: the interrupts are to be looked at before the next instruction; the stage's blocks,
/// the code pages it ran from lately, and the page it is running code from (which `key_at` takes instead of a walk).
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

/// Whether the instruction (as fetched) is a call: JAL or JALR with ra or t0 as the link (C.JALR's too).
pub(super) fn is_call(raw: u32) -> bool {
    let Some((i, _)) = decode(raw) else {
        return false;
    };
    let rd = (i >> 7) & 31;
    matches!(i & 0x7f, 0x6f | 0x67) && (rd == 1 || rd == 5)
}

/// Whether the instruction may go elsewhere than on: the jumps and branches, and SYSTEM (whose ECALL, SRET and the
/// traps of its others do).
pub(super) fn may_branch(raw: u32) -> bool {
    match decode(raw) {
        Some((i, _)) => matches!(i & 0x7f, 0x6f | 0x67 | 0x63 | 0x73),
        None => true,
    }
}

/// What became of the address translation, and whether every processor must see it (a remote fence), from the
/// effects of system instructions; whether the interrupts are to be looked at.
pub(super) fn apply(v: &mut V, effects: &[SysEffect]) {
    let mut broadcast = false;
    for e in effects {
        match e {
            // (an SFENCE.VMA of an ASID drops the non-global translations of every ASID, of an address that page's of
            // every ASID: more than asked, which the architecture allows)
            SysEffect::TlbFlushAll | SysEffect::TranslationChanged => {
                forget(v);
                v.flush(Flush::All);
                v.rt.sum_pages.clear();
            }
            SysEffect::TlbFlushAsid(_) | SysEffect::AddressSpaceChanged => {
                forget(v);
                v.flush(Flush::NonGlobal);
            }
            SysEffect::TlbFlushPage(va) => {
                forget(v);
                v.flush(Flush::Page(*va));
            }
            SysEffect::RemoteTlbFlush => {
                forget(v);
                v.flush(Flush::All);
                v.rt.sum_pages.clear();
                broadcast = true;
            }
            SysEffect::AccessChanged => {
                v.rt.forget_walks();
                v.rt.access_changed();
            }
            SysEffect::InterruptWindow => v.own.look = true,
            SysEffect::ModeChanged => unsafe {
                *v.rt.ctx32(ctx::FS) = (v.rt.st.fs() != crate::arch::sstatus::OFF) as u32;
            },
            SysEffect::CodeChanged => {}
        }
    }
    if broadcast {
        v.broadcast_tlbi();
    }
}

/// The state a trap and SRET read and write, from the context block (where translated code keeps it): the PC, the
/// reservation.
fn state_from_ctx(rt: &mut Runtime) {
    rt.monitor_from_ctx();
    // SAFETY: the context block is the vCPU's, in the linear memory
    rt.st.pc = unsafe { *rt.ctx64(ctx::PC) };
}

/// And back.
fn state_to_ctx(rt: &mut Runtime) {
    rt.monitor_to_ctx();
    // SAFETY: as in `state_from_ctx`
    unsafe { *rt.ctx64(ctx::PC) = rt.st.pc };
}

/// The instruction at the PC in the context block, as fetched.
fn insn_at(rt: &mut Runtime, pc: u64) -> Option<u32> {
    let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc).ok()?;
    let lo = rt.core.mem.read_u16(pa).ok()?;
    Some(lo as u32)
}

/// The ECALL a unit left in front of (`step::SYSCALL`), when the processor's operating system is outside it: the stop
/// with its cause, the PC at the ECALL (where `sepc` would point: the system steps over it), no reservation open.
fn stop_for_system(v: &mut V, step: u32) -> Option<Exit> {
    let rt = &mut *v.rt;
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if step != tm_engine::layout::step::SYSCALL || !unsafe { &*rt.machine }.user_only() {
        return None;
    }
    // SAFETY: the context block is the vCPU's
    let pc = unsafe { *rt.ctx64(ctx::PC) };
    if insn_at(rt, pc)? != 0x73 {
        return None;
    }
    rt.st.reservation = None;
    // (the context block's too: it is copied back to the state when the run leaves translated code)
    rt.monitor_to_ctx();
    Some(crate::user::stop(&Exception {
        cause: cause::ECALL_U,
        tval: 0,
    }))
}

/// The ECALL at U-mode (`step::SYSCALL`) or the SRET at S-mode (`step::SYSRET`) a unit left in front of, run on the
/// context block: the trap taken to S-mode, or the return from it, as the reference does, and the short path goes on
/// at the new level. False: not here (the reference runs it).
fn switch_level(v: &mut V, step: u32) -> bool {
    let rt = &mut *v.rt;
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if unsafe { &*rt.machine }.user_only() {
        return false;
    }
    state_from_ctx(rt);
    let pc = rt.st.pc;
    if step == tm_engine::layout::step::SYSCALL {
        if rt.st.level != level::U || insn_at(rt, pc) != Some(0x73) {
            return false;
        }
        exc::take(&mut rt.st, cause::ECALL_U as u64, 0, pc);
    } else {
        if rt.st.level == level::U {
            return false;
        }
        // (SRET's other half is 0x1020: an SRET is all 4 bytes)
        let Ok(pa) = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc) else {
            return false;
        };
        if rt.core.mem.read_u32(pa).ok() != Some(super::SRET) {
            return false;
        }
        let mut fx = Vec::new();
        let machine = rt.machine;
        let (r, _) = rt.with_memory(unsafe { &mut *machine }, |m, st| {
            sys::exec(st, m, super::SRET, &mut fx)
        });
        if r != sys::Sys::Return {
            return false;
        }
        // (an interrupt the return enables, pending: the dispatcher takes it)
        // SAFETY: as above
        if sys::pending_on(&mut rt.st, unsafe { &mut *machine }) != 0 {
            unsafe { *rt.ctx32(ctx::ATTN) |= ATTN_CHECK };
        }
        v.own.look = true;
    }
    state_to_ctx(&mut v.rt);
    true
}

impl Arch for Rv {
    type Isa = Riscv64;
    type Rt = Runtime;
    type Own = Own;
    type Op = ();
    type Mode = ArchState;
    type Unit = Unit;
    type Emitted = lower::Emitted;
    type Table = EntryTable;
    const PC: u64 = ctx::PC;
    /// (SBI's remote fences: every hart forgets its translations before the call returns)
    const BROADCAST_TLBI: bool = true;
    // (a unit's head leaves at once when the block's attention word is set)
    const COMPILE_AHEAD: bool = true;

    fn new_rt(core: Core<Rv>, st: ArchState) -> Box<Runtime> {
        let access = st.csr.sstatus & (crate::arch::sstatus::SUM | crate::arch::sstatus::MXR);
        Box::new(Runtime {
            core,
            st,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Platform,
            pending: None,
            ref_tlb: Tlb::default(),
            fx: Vec::new(),
            sum_pages: Vec::new(),
            access,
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
        st.level
    }
    fn user(l: u8) -> bool {
        l == level::U
    }
    fn walk(mode: &ArchState, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()> {
        let a = Access {
            write: false,
            fetch: u == Use::Fetch,
            user,
            sum: false,
            mxr: false,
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
        // (the walk writes nothing: the accessed and dirty bits are the guest's to set, Svade)
        Self::walk(mode, mem, va, u, user)
    }
    fn translatable(_st: &ArchState) -> bool {
        true
    }

    fn to_ctx(v: &mut V) {
        let rt = &mut *v.rt;
        unsafe {
            for r in 0..32 {
                *rt.ctx64(ctx::X + 8 * r as u64) = rt.st.x[r];
            }
            *rt.ctx64(ctx::PC) = rt.st.pc;
            *rt.ctx32(ctx::EXC) = 0;
            *rt.ctx32(ctx::STEP) = 0;
            *rt.ctx32(ctx::DEPTH) = 0;
            *rt.ctx32(ctx::CALLT) = 0;
            *rt.ctx32(ctx::JSLOT) = 0;
            *rt.ctx32(ctx::WHY) = 0;
        }
        rt.f_to_ctx();
        rt.v_to_ctx();
        rt.monitor_to_ctx();
    }
    fn from_ctx(v: &mut V) {
        let rt = &mut *v.rt;
        rt.f_from_ctx();
        rt.v_from_ctx();
        rt.monitor_from_ctx();
        unsafe {
            for r in 1..32 {
                rt.st.x[r] = *rt.ctx64(ctx::X + 8 * r as u64);
            }
            rt.st.pc = *rt.ctx64(ctx::PC);
        }
    }
    fn key_at(v: &mut V, va: u64) -> Option<Key> {
        let l = v.rt.st.level;
        // (the page the stage is running code from)
        if v.own.page.va == va & !0xfff && v.own.page.level == l {
            return Some(Key {
                pa: v.own.page.pa | (va & 0xfff),
                cpl: l,
            });
        }
        let rt = &mut *v.rt;
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, va).ok()?;
        Some(Key { pa, cpl: l })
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
            v.rt.st.reservation = None;
            return Some(Err(crate::user::stop(&e)));
        }
        let pc = v.rt.st.pc;
        exc::raise(&mut v.rt.st, e, pc);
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
                // (a remote fence another processor made is seen before this one's next instruction)
                let g = tlbi.load(Ordering::Acquire);
                if g != *tlbi_seen {
                    *tlbi_seen = g;
                    m.tlb.flush();
                    flushed = true;
                }
                let word = m.fetch(st, st.pc).ok().map(|(raw, _)| raw);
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
        snap: &Snap<Rv>,
        orig: u64,
        more: &[u64],
        leaves: &dyn Fn(u64) -> bool,
    ) -> Option<Unit> {
        let mut decode = |va: u64| -> Option<u32> {
            if va & 1 != 0 {
                return None;
            }
            let mut b = [0u8; 4];
            let (n, pa, second) = snap.code(va, &mut b)?;
            if n < 2 {
                return None;
            }
            let lo = u16::from_le_bytes([b[0], b[1]]);
            if crate::rvc::length(lo) == 2 {
                snap.took(va, 2, pa, None)?;
                return Some(lo as u32);
            }
            if n < 4 {
                return None;
            }
            snap.took(va, 4, pa, second)?;
            Some(u32::from_le_bytes(b))
        };
        // (a switch's jump table is read with the code)
        let mut read32 = |va: u64| snap.read32(va);
        tm_engine::unit::discover(
            &RvCode,
            orig,
            more,
            &mut decode,
            leaves,
            &mut read32,
            // (only the code that has run: the stage marks it, `tm_engine::dispatch::Ran`)
            &|va| snap.ran(va),
        )
    }
    fn facts(u: &Unit) -> (Vec<u64>, u64, u64, u32) {
        (u.entries.clone(), u.lo, u.hi, u.insns as u32)
    }
    fn callees(u: &Unit) -> (Vec<u64>, std::collections::HashSet<u64>) {
        tm_engine::unit::callees(&RvCode, u)
    }
    fn lower(
        u: &mut Unit,
        _snap: &Snap<Rv>,
        level: u8,
        slot: u32,
        tbase: u32,
        _cbase: u64,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        _op_index: &mut dyn FnMut(()) -> u32,
        guest64: bool,
    ) -> (lower::Emitted, Option<(EntryTable, Vec<(u32, u32)>)>) {
        lower::settle_entries(u);
        let table = u
            .has_indirect_jump
            .then(|| EntryTable::plan(&u.entries, u.lo));
        let out = lower::emit(
            u,
            level == level::U,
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
        super::glue::glue_modules(m)
    }
    fn runtime() -> Vec<tm_engine::host::RtFn> {
        rt::runtime()
    }
}
