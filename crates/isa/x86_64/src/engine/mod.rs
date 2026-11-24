//! The translating engine for x86-64: the shared dispatcher ([`tm_engine::dispatch`]) with what is x86's.
//!
//! One guest function (the code reachable from the target of a CALL, up to its returns) becomes one wasm function.
//! A guest CALL is a wasm call, a guest RET a wasm return. The general registers and the flags of the last
//! operation are wasm locals for the whole activation; they are written to the context block only at calls and
//! when the unit leaves. Whatever the unit does not translate (privileged instructions, floating point for now)
//! is run by the reference meaning (`crate::step`), as is code that has not run often enough to be
//! translated.

pub mod emit;
pub mod interp;
pub mod rt;
pub mod unit;

/// (the ISA-independent part, shared with the other instruction sets' engines)
pub use tm_engine::host;

use std::sync::atomic::{AtomicU32, AtomicU64};

use iced_x86::{FlowControl, Instruction};
use tm_engine::dispatch::{Before, Reference, Said, Target};
use tm_engine::rt::Core;
use tm_engine::shape::EntryTable;
use tm_engine_api::Exit;

use crate::arch::{Activity, rflags, seg};
use crate::effect::{Access, SysEffect};
use crate::flags::materialize;
use crate::paging::{self, PagingMode};
use crate::step::{Step, deliver_exception, deliver_interrupt, step};
use crate::sys::insn::is_sys_cached;
use crate::{ArchState, Platform as Machine, WalkMem, X86_64};
use rt::{Runtime, ctx};
use unit::{Unit, X86};

pub use interp::InterpEngine;
pub use tm_engine::dispatch::{HOT, Stats};

/// What the vCPUs of an x86 engine share (its vector and floating-point operations by index).
pub type World = tm_engine::world::World<rt::Op>;

/// The translating engine for x86-64.
pub type FnEngine = tm_engine::dispatch::FnEngine<Translating>;
pub type FnVcpu = tm_engine::dispatch::FnVcpu<Translating>;

/// x86-64, as the translating engine sees it.
pub struct Translating;

/// The machine while no translated code runs (the runtime's pointer is never null).
struct NoMachine;
impl crate::Platform for NoMachine {
    fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _: u64, _: u32, _: u64) {}
    fn io_in(&mut self, _: u16, _: u32) -> u32 {
        0
    }
    fn io_out(&mut self, _: u16, _: u32, _: u32) {}
    fn tsc(&mut self) -> u64 {
        0
    }
    fn msr_read(&mut self, _: u32) -> Option<u64> {
        None
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Option<()> {
        None
    }
    fn cr8_read(&mut self) -> u64 {
        0
    }
    fn cr8_write(&mut self, _: u64) {}
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        [0; 4]
    }
    fn random(&mut self) -> u64 {
        0
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        None
    }
    fn acknowledge_interrupt(&mut self, _: u8) {}
}

/// What the system semantics said, as the dispatcher takes it.
fn said(effects: &mut Vec<SysEffect>, out: &mut Vec<Said>) {
    for e in effects.drain(..) {
        match e {
            SysEffect::TlbFlushAll | SysEffect::TlbFlushNonGlobal => out.push(Said::Flush {
                page: None,
                broadcast: false,
            }),
            // one page: the other remembered translations stay
            SysEffect::TlbFlushPage(va) => out.push(Said::Flush {
                page: Some(va),
                broadcast: false,
            }),
            // (the interrupts are looked at on every turn)
            SysEffect::ModeChanged | SysEffect::InterruptWindow => {}
        }
    }
}

fn exit_of(r: Step, st: &ArchState) -> Result<(), Exit> {
    match r {
        Step::Done | Step::Halted => Ok(()),
        Step::Shutdown => Err(Exit::Shutdown),
        Step::Unsupported(what) => Err(Exit::Unsupported { rip: st.rip, what }),
    }
}

fn walk(rt: &Runtime, va: u64, access: Access) -> Option<u64> {
    let st = &rt.st;
    paging::walk(&PagingMode::of(st), &rt.mem, va, access, st.cpl() == 3)
        .ok()
        .map(|l| l.page | (va & 0xfff))
}

impl Target for Translating {
    type Isa = X86_64;
    type Op = rt::Op;
    type Set = X86;
    type Rt = Runtime;
    const NAME: &'static str = "fn";
    const PC: u64 = ctx::RIP;
    const PC_SHIFT: u32 = 1;
    const MAX_INSN: usize = 15;
    const BROADCAST_TLBI: bool = false;

    fn new_rt(core: Core<rt::Op>, state: ArchState) -> Runtime {
        Runtime {
            core,
            st: state,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Machine,
            pending: None,
            tlb_mode: None,
        }
    }
    fn state(rt: &Runtime) -> &ArchState {
        &rt.st
    }
    fn state_mut(rt: &mut Runtime) -> &mut ArchState {
        &mut rt.st
    }
    fn pc(st: &ArchState) -> u64 {
        st.rip
    }
    fn level(st: &ArchState) -> u8 {
        st.cpl()
    }
    fn user(level: u8) -> bool {
        level == 3
    }
    fn set(_level: u8) -> X86 {
        X86
    }
    fn code_pa(rt: &mut Runtime, va: u64) -> Option<u64> {
        walk(rt, va, Access::Execute)
    }
    fn walk_code(rt: &Runtime, va: u64) -> Option<u64> {
        walk(rt, va, Access::Execute)
    }
    fn walk_data(rt: &Runtime, va: u64) -> Option<u64> {
        walk(rt, va, Access::Read)
    }
    fn decode(bytes: &[u8], va: u64) -> Option<Instruction> {
        let i = iced_x86::Decoder::with_ip(64, bytes, va, iced_x86::DecoderOptions::NONE).decode();
        (!i.is_invalid()).then_some(i)
    }
    fn settle_entries(unit: &mut Unit, _level: u8) {
        emit::settle_entries(unit);
    }
    fn emit(
        unit: &mut Unit,
        level: u8,
        slot: u32,
        tbase: u32,
        table: Option<EntryTable>,
        shared_memory: bool,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        world: &World,
    ) -> Vec<u8> {
        emit::emit(
            unit,
            level == 3,
            slot,
            tbase,
            table,
            shared_memory,
            slot_for,
            &mut |op| world.op_index(op),
        )
        .wasm
    }

    fn to_ctx(rt: &mut Runtime) {
        let st = &rt.st;
        unsafe {
            for r in 0..16 {
                *rt.ctx64(ctx::GPR + 8 * r as u64) = st.gpr[r];
            }
            *rt.ctx64(ctx::RIP) = st.rip;
            *rt.ctx32(ctx::FK) = 0; // the flags as they are
            *rt.ctx32(ctx::FSZ) = 8;
            *rt.ctx64(ctx::FR) = st.rflags & rflags::ARITH;
            *rt.ctx64(ctx::RFLAGS_OTHER) = st.rflags & !rflags::ARITH;
            *rt.ctx64(ctx::FS_BASE) = st.seg[seg::FS].base;
            *rt.ctx64(ctx::GS_BASE) = st.seg[seg::GS].base;
            std::ptr::copy_nonoverlapping(
                st.fpu.xmm.as_ptr() as *const u8,
                rt.ctx64(ctx::XMM) as *mut u8,
                256,
            );
        }
    }

    fn from_ctx(rt: &mut Runtime) {
        unsafe {
            for r in 0..16 {
                rt.st.gpr[r] = *rt.ctx64(ctx::GPR + 8 * r as u64);
            }
            rt.st.rip = *rt.ctx64(ctx::RIP);
            let arith = materialize(
                *rt.ctx32(ctx::FK),
                *rt.ctx32(ctx::FSZ),
                *rt.ctx64(ctx::FA),
                *rt.ctx64(ctx::FB),
                *rt.ctx64(ctx::FR),
                *rt.ctx64(ctx::FX),
            );
            rt.st.rflags =
                (*rt.ctx64(ctx::RFLAGS_OTHER) & !rflags::ARITH) | (arith & rflags::ARITH);
            std::ptr::copy_nonoverlapping(
                rt.ctx64(ctx::XMM) as *const u8,
                rt.st.fpu.xmm.as_mut_ptr() as *mut u8,
                256,
            );
        }
    }

    /// 64-bit code, outside an interrupt shadow.
    fn translatable(st: &ArchState) -> bool {
        st.long_mode_code() && !st.interrupt_shadow
    }

    fn enter(rt: &mut Runtime, machine: &mut (dyn Machine + '_)) {
        rt.machine = unsafe { std::mem::transmute::<&mut dyn Machine, *mut dyn Machine>(machine) };
        rt::CURRENT.with(|c| c.set(rt));
    }
    fn leave(rt: &mut Runtime) {
        rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
        rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Machine;
    }

    fn flush(rt: &mut Runtime, page: Option<u64>) {
        match page {
            Some(va) => rt.tlb_flush_page(va),
            None => rt.tlb_flush(),
        }
    }

    fn before(
        rt: &mut Runtime,
        machine: &mut (dyn Machine + '_),
        _look: &mut bool,
        out: &mut Vec<Said>,
    ) -> Before {
        if rt.st.activity == Activity::Shutdown {
            return Before::Exit(Exit::Shutdown);
        }
        if rt.st.rflags & rflags::IF != 0
            && !rt.st.interrupt_shadow
            && let Some(v) = machine.pending_interrupt()
        {
            machine.acknowledge_interrupt(v);
            let mut wm = WalkMem {
                mem: &rt.core.mem,
                platform: machine,
            };
            let mut effects = Vec::new();
            let r = deliver_interrupt(&mut rt.st, &mut wm, v, &mut effects);
            said(&mut effects, out);
            return match exit_of(r, &rt.st) {
                Ok(()) => Before::Again,
                Err(e) => Before::Exit(e),
            };
        }
        if rt.st.activity == Activity::Halted {
            return Before::Exit(Exit::Halted);
        }
        Before::Run
    }

    fn deliver_pending(
        rt: &mut Runtime,
        machine: &mut (dyn Machine + '_),
        out: &mut Vec<Said>,
    ) -> Option<Result<(), Exit>> {
        let e = rt.pending.take()?;
        let mut wm = WalkMem {
            mem: &rt.core.mem,
            platform: machine,
        };
        let mut effects = Vec::new();
        let r = deliver_exception(&mut rt.st, &mut wm, e, &mut effects);
        said(&mut effects, out);
        Some(exit_of(r, &rt.st))
    }

    /// The instruction at RIP.
    fn reference(
        rt: &mut Runtime,
        machine: &mut (dyn Machine + '_),
        out: &mut Vec<Said>,
        _attention: &AtomicU32,
        _tlbi: (&AtomicU64, &mut u64),
    ) -> Reference {
        let mut wm = WalkMem {
            mem: &rt.core.mem,
            platform: machine,
        };
        // (a call makes the next address the entry of a function; only 64-bit code is translated: the hint is
        // for it)
        let decoded = if rt.st.long_mode_code() {
            crate::step::decode(&rt.st, &mut wm).ok()
        } else {
            None
        };
        let at_call = decoded.is_some_and(|i| {
            matches!(
                i.flow_control(),
                FlowControl::Call | FlowControl::IndirectCall
            ) && !is_sys_cached(&i)
        });
        let next_if_straight = decoded
            .filter(|i| i.flow_control() == FlowControl::Next && !is_sys_cached(i))
            .map(|i| i.next_ip());
        let mut effects = Vec::new();
        let r = step(&mut rt.st, &mut wm, &mut effects);
        said(&mut effects, out);
        // (an exception delivered by the step, or a string instruction that is not finished, goes elsewhere)
        let straight = matches!(r, Step::Done) && next_if_straight == Some(rt.st.rip);
        Reference {
            result: exit_of(r, &rt.st),
            at_call,
            straight,
            steps: 1,
            flushed: false,
        }
    }
}
