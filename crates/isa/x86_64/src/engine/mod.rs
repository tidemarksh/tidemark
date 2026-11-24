//! The engines for x86-64: what is x86's in the shared translating engine ([`tm_engine::dispatch`]: [`Translating`],
//! and the search for a function's code, [`X86`]) and in the shared interpreting one ([`tm_engine::interp`]:
//! [`Interpreting`]).
//!
//! One guest function (the code reachable from the target of a CALL, up to its returns) becomes one wasm function.
//! A guest CALL is a wasm call, a guest RET a wasm return. The general registers and the flags of the last
//! operation are wasm locals for the whole activation; they are written to the context block only at calls and
//! when the unit leaves. Whatever the unit does not translate (privileged instructions, floating point for now)
//! is run by the reference meaning (`crate::step`), as is code that has not run often enough to be
//! translated.

pub mod lower;
pub mod rt;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64};

use iced_x86::{FlowControl, Instruction};
use tm_engine::dispatch::{Before, Reference, Said, Target};
use tm_engine::interp::{Interpret, Slice};
use tm_engine::rt::Core;
use tm_engine::shape::EntryTable;
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState, rflags, seg};
use crate::effect::{Access, SysEffect};
use crate::flags::materialize;
use crate::paging::{self, PagingMode};
use crate::step::{Step, deliver_exception, deliver_interrupt, step};
use crate::sys::insn::is_sys_cached;
use crate::{Platform as Machine, WalkMem, X86_64};
use rt::{Runtime, ctx};

pub use tm_engine::dispatch::{HOT, Stats};
/// (the ISA-independent part, shared with the other instruction sets' engines)
pub use tm_engine::host;
pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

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
        lower::settle_entries(unit);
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
        lower::emit(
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

    fn runtime() -> Vec<tm_engine::host::RtFn> {
        use rt::*;
        let addrs: [*const (); 11] = [
            rt_load as *const (),
            rt_store as *const (),
            rt_load128 as *const (),
            rt_store128 as *const (),
            rt_flags as *const (),
            rt_div as *const (),
            rt_mulhi as *const (),
            rt_slot as *const (),
            rt_vop as *const (),
            rt_fop as *const (),
            rt_cas as *const (),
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
            let mut effects = std::mem::take(&mut rt.fx);
            let r = deliver_interrupt(&mut rt.st, &mut wm, v, &mut effects);
            said(&mut effects, out);
            rt.fx = effects;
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
        let mut effects = std::mem::take(&mut rt.fx);
        let r = deliver_exception(&mut rt.st, &mut wm, e, &mut effects);
        said(&mut effects, out);
        rt.fx = effects;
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
        let mut effects = std::mem::take(&mut rt.fx);
        let r = step(&mut rt.st, &mut wm, &mut effects);
        said(&mut effects, out);
        rt.fx = effects;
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

pub type Unit = tm_engine::unit::Unit<Instruction>;
pub type Block = tm_engine::unit::Block<Instruction>;

/// x86-64's instructions (64-bit code).
pub struct X86;

impl Insns for X86 {
    type Insn = Instruction;
    fn next(&self, _at: u64, i: &Instruction) -> u64 {
        i.next_ip()
    }
    fn flow(&self, _at: u64, i: &Instruction) -> Flow {
        if is_sys_cached(i) {
            return Flow::Reference {
                falls_through: i.flow_control() == FlowControl::Next,
            };
        }
        match i.flow_control() {
            FlowControl::Next => Flow::Next,
            FlowControl::Call => Flow::Call(Some(i.near_branch_target())),
            FlowControl::IndirectCall => Flow::Call(None),
            FlowControl::UnconditionalBranch => Flow::Branch(i.near_branch_target()),
            FlowControl::ConditionalBranch => Flow::CondBranch(i.near_branch_target()),
            FlowControl::IndirectBranch => Flow::Jump,
            _ => Flow::End,
        }
    }
    /// two zero bytes (`add [rax], al`)
    fn is_padding(&self, i: &Instruction) -> bool {
        i.len() == 2
            && i.mnemonic() == iced_x86::Mnemonic::Add
            && i.memory_base() == iced_x86::Register::RAX
            && i.memory_index() == iced_x86::Register::None
            && i.memory_displacement64() == 0
            && i.op1_register() == iced_x86::Register::AL
            && i.op0_kind() == iced_x86::OpKind::Memory
    }
    fn jump_table(
        &self,
        insns: &BTreeMap<u64, Instruction>,
        _at: u64,
        jump: &Instruction,
        entry: u64,
        read32: &mut dyn FnMut(u64) -> Option<u32>,
    ) -> Vec<u64> {
        jump_table(insns, jump, entry, read32)
    }
}

/// Follow the code reachable from `entry` and from `more` (see [`tm_engine::unit::discover`]).
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<Instruction>,
    leaves: &dyn Fn(u64) -> bool,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Option<Unit> {
    tm_engine::unit::discover(&X86, entry, more, decode, leaves, read32)
}

/// The successors of a block inside the unit (see [`tm_engine::unit::successors`]).
pub fn successors(u: &Unit, b: usize) -> Vec<usize> {
    tm_engine::unit::successors(&X86, u, b)
}

/// The targets of the jump table behind an indirect jump, when the code before the jump is one of the shapes
/// compilers give a `switch`:
///
/// ```text
/// lea B, [rip + T] ... movsxd R, dword [B + I*4] ; add R, B ; jmp R      (position-independent: T + entry)
/// jmp qword [T + I*8]                                                      (absolute entries)
/// ```
///
/// The number of entries is taken from the comparison that guards the jump (`cmp I, n` and `ja` / `jae` just
/// before); without one nothing is recovered. Entries must point into the function (at most 64 KiB after its
/// entry). A target that is not really one costs a block that is never run; a target that is missed is learned
/// when it is jumped to.
fn jump_table(
    insns: &BTreeMap<u64, Instruction>,
    jump: &Instruction,
    entry: u64,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Vec<u64> {
    use iced_x86::{Mnemonic, OpKind, Register};
    const MOST: u64 = 1024;
    let plausible = |t: u64| t >= entry && t - entry < 0x1_0000;
    let mut targets = Vec::new();
    // the instructions just before the jump (in address order, contiguous)
    let mut back: Vec<&Instruction> = Vec::new();
    let mut at = jump.ip();
    for (&a, i) in insns.range(..jump.ip()).rev().take(16) {
        if i.next_ip() != at {
            break;
        }
        back.push(i);
        at = a;
    }
    // the guard: cmp I, n followed by ja (n + 1 entries) or jae (n entries)
    let mut entries = 0u64;
    for w in back.windows(2) {
        let (jcc, cmp) = (w[0], w[1]);
        if cmp.mnemonic() == Mnemonic::Cmp
            && cmp.op0_kind() == OpKind::Register
            && matches!(
                cmp.op1_kind(),
                OpKind::Immediate8
                    | OpKind::Immediate8to32
                    | OpKind::Immediate8to64
                    | OpKind::Immediate32
                    | OpKind::Immediate32to64
            )
        {
            let n = cmp.immediate(1);
            entries = match jcc.mnemonic() {
                Mnemonic::Ja => n + 1,
                Mnemonic::Jae => n,
                _ => 0,
            };
            if entries != 0 {
                break;
            }
        }
    }
    if entries == 0 || entries > MOST {
        return targets;
    }
    // absolute: jmp [T + I*8] (no base register)
    if jump.op0_kind() == OpKind::Memory {
        if jump.memory_base() == Register::None
            && jump.memory_index() != Register::None
            && jump.memory_index_scale() == 8
        {
            let table = jump.memory_displacement64();
            for k in 0..entries {
                let (Some(lo), Some(hi)) = (read32(table + 8 * k), read32(table + 8 * k + 4))
                else {
                    break;
                };
                let t = (hi as u64) << 32 | lo as u64;
                if !plausible(t) {
                    break;
                }
                targets.push(t);
            }
        }
        targets.sort_unstable();
        targets.dedup();
        return targets;
    }
    if jump.op0_kind() != OpKind::Register {
        return targets;
    }
    // position-independent
    let full = |r: Register| r.full_register();
    let target_reg = full(jump.op0_register());
    // add X, Y with X the jump's register: one of X, Y is the table's base, the other the loaded entry
    let Some(add) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Add
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Register
            && full(i.op0_register()) == target_reg
    }) else {
        return targets;
    };
    let pair = [full(add.op0_register()), full(add.op1_register())];
    // movsxd E, dword [B + I*4] with {E, B} the pair
    let Some(load) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Movsxd
            && i.op1_kind() == OpKind::Memory
            && i.memory_index_scale() == 4
            && i.memory_displacement64() == 0
            && {
                let (e, b) = (full(i.op0_register()), full(i.memory_base()));
                (e == pair[0] && b == pair[1])
                    || (e == pair[1] && b == pair[0])
                    || (e == b && pair.contains(&e))
            }
    }) else {
        return targets;
    };
    let base = full(load.memory_base());
    // lea B, [rip + T]
    let Some(lea) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Lea
            && full(i.op0_register()) == base
            && i.is_ip_rel_memory_operand()
    }) else {
        return targets;
    };
    let table = lea.ip_rel_memory_address();
    for k in 0..entries {
        let Some(e) = read32(table + 4 * k) else {
            break;
        };
        let t = table.wrapping_add(e as i32 as i64 as u64);
        if !plausible(t) {
            break;
        }
        targets.push(t);
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// The interpreting engine for x86-64.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// x86-64, as the interpreting engine sees it.
pub struct Interpreting;

impl Interpret for Interpreting {
    type Isa = X86_64;
    type Own = Vec<SysEffect>;
    const NAME: &'static str = "interp";
    const BROADCAST_TLBI: bool = false;

    /// the linear address of the instruction
    fn at(st: &ArchState) -> u64 {
        st.seg[seg::CS].base.wrapping_add(st.rip)
    }
    fn forget(_: &mut Vec<SysEffect>) {}
    fn run(
        st: &mut ArchState,
        fx: &mut Vec<SysEffect>,
        mem: &PhysMem,
        machine: &mut (dyn Machine + '_),
        slice: &mut Slice<'_>,
    ) -> Result<(), Exit> {
        while let Some(go) = slice.next() {
            if st.activity == Activity::Shutdown {
                return Err(Exit::Shutdown);
            }
            // (a halted processor looks for an interrupt every time; the processor's own timer and the 8259s raise
            // them without a kick)
            if (go.look || st.activity == Activity::Halted)
                && st.rflags & rflags::IF != 0
                && !st.interrupt_shadow
                && let Some(v) = machine.pending_interrupt()
            {
                machine.acknowledge_interrupt(v);
                let mut wm = WalkMem {
                    mem,
                    platform: machine,
                };
                let r = deliver_interrupt(st, &mut wm, v, fx);
                fx.clear();
                exit_of(r, st)?;
            }
            if st.activity == Activity::Halted || st.activity == Activity::WaitForSipi {
                return Err(Exit::Halted);
            }
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            let r = step(st, &mut wm, fx);
            // (what the system semantics say needs nothing here: nothing is remembered, and the interrupts are
            // looked at often)
            fx.clear();
            exit_of(r, st)?;
            slice.done();
        }
        Ok(())
    }
}
