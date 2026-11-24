//! The translating engine for arm64: the shared dispatcher ([`tm_engine::dispatch`]) with what is arm64's. Code
//! that has not run often enough, and the instructions units leave to the reference (system instructions, floating
//! point and SIMD for now), run by the reference meaning (`crate::step`) on the reference's remembered translations
//! ([`super::tlb`]). A TLBI reaches every processor without an interrupt (the architecture broadcasts it).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tm_engine::dispatch::{Before, Reference, Said, Target};
use tm_engine::rt::Core;
use tm_engine::shape::EntryTable;
use tm_engine::world::World;
use tm_engine_api::Exit;

use super::emit;
use super::rt::{self, NoMachine, Runtime, ctx};
use super::tlb::Tlb;
use super::unit::{A64, Unit};
use crate::arch::{Activity, ArchState};
use crate::exc::{self, Kind as ExcKind};
use crate::mem::Memory;
use crate::mmu::{Access, translate};
use crate::step::{Step, SysEffect, step_checking};
use crate::sys::{self, Interrupts};
use crate::{Arm64, Platform};

pub use tm_engine::dispatch::{HOT, Stats};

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
        emit::settle_entries(unit, level == 0);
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
        emit::emit(
            unit,
            level == 0,
            slot,
            tbase,
            table,
            shared_memory,
            slot_for,
        )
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
        let mut effects = Vec::new();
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
