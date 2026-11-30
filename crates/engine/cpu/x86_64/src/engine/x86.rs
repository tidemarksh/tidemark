//! What the dispatcher needs of x86: the context block from and to the architectural state, the block interpreter (the
//! interpreter of decoded blocks, with the reference for what it does not decode), the effects of system
//! instructions on the address translation.

use std::sync::atomic::Ordering;

use iced_x86::Instruction;
use tm_engine_api::PhysMem;

use super::rt::{self, ctx};
use super::{blocks, emit, unit};
use crate::Platform as Machine;
use crate::WalkMem;
use crate::arch::{Activity, ArchState};
use crate::arch::{rflags, seg};
use crate::effect::{Access, SysEffect};
use crate::flags::materialize;
use crate::paging::{self, PagingMode};
use crate::step::Step;
use crate::step::{deliver_exception, deliver_interrupt, step};
use crate::sys::insn::is_sys_cached;
use tm_engine::dispatch::{Arch, Before, Core, Flush, Key, Mapped, Snap, TranslatingVcpu, Use};
use tm_engine::shape::EntryTable;
use tm_engine::wasm::Memories;
use tm_engine_api::Exit;

/// What a vCPU keeps for x86: the block interpreter (the page it runs code from, the decoded blocks) and the effects of
/// system instructions not applied yet.
pub struct Own {
    /// the page the block interpreter runs code from
    pub(super) page: blocks::CodePage,
    /// accesses of the reference that the remembered translations did not cover: (address, length, write)
    pub(super) fills: Vec<(u64, u64, bool)>,
    pub(super) interp: blocks::Interp,
    pub(super) effects: Vec<SysEffect>,
}

impl Own {
    /// `cpus`: the machine's processors (the decoded blocks' room is shared out above 8).
    pub(super) fn new(cpus: usize) -> Own {
        Own {
            page: blocks::CodePage {
                va: u64::MAX,
                cpl: 0,
                pa: 0,
                store: 0,
            },
            fills: Vec::new(),
            // (up to 8 processors: the full size each, as measured so far. Above: 128 MiB for all together, 72
            // bytes an instruction. With 16 at half the full size each, 576 MiB, Go's build still ran the VM out of
            // its 1.4 GiB of heap after 92 s.)
            interp: blocks::Interp::new(if cpus <= 8 {
                blocks::MAX_OPS
            } else {
                (128 << 20) / 72 / cpus
            }),
            effects: Vec::new(),
        }
    }
}

/// The runtime of a vCPU: the dispatcher's part and the architectural state.
pub(super) fn new_rt(core: Core<X86>, st: ArchState) -> Box<rt::Runtime> {
    Box::new(rt::Runtime {
        core,
        st,
        machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Machine,
        pending: None,
        tlb_mode: None,
        last_leaf: None,
        ops: Vec::new(),
    })
}

/// Whether code at this privilege level is user code.
pub(super) fn user(level: u8) -> bool {
    level == 3
}

/// The machine while no translated code runs (the runtime functions are called only inside a run).
pub(super) struct NoMachine;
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

/// Instructions a unit does not translate: the reference runs them, one at a time.
/// Whether the reference runs the instruction for translated code (a unit ends its block at it).
pub fn is_terminal(i: &Instruction) -> bool {
    // (cli and sti are translated; in user code, and where an interrupt waits, the unit still leaves them
    // to the reference)
    // (2026-11-24: swapgs too, in kernel code. Counted, Go at 16 processors: of 81 M instructions the reference ran
    // for translated code, 24.6 M were swapgs: one on the way into the kernel and one on the way out, each a turn of
    // the dispatcher with the instruction decoded and stepped.)
    is_sys_cached(i)
        && !matches!(
            i.mnemonic(),
            iced_x86::Mnemonic::Cli
                | iced_x86::Mnemonic::Sti
                | iced_x86::Mnemonic::Rdtsc
                | iced_x86::Mnemonic::Rdtscp
                | iced_x86::Mnemonic::Swapgs
        )
        && !emit::reads_sel_or_cr2(i)
}

/// The paging mode of a state (what a walk depends on).
pub(super) type Mode = PagingMode;
pub(super) fn mode(st: &ArchState) -> Mode {
    PagingMode::of(st)
}
/// The privilege level code runs at (3: user).
pub(super) fn level(st: &ArchState) -> u8 {
    st.cpl()
}
fn access(u: Use) -> Access {
    match u {
        Use::Fetch => Access::Execute,
        Use::Read => Access::Read,
    }
}
fn mapped(l: paging::Leaf) -> Mapped {
    Mapped {
        page: l.page,
        size: l.size,
        global: l.global,
    }
}
/// Walk the paging structures for `va` (setting accessed bits, as the processor does).
pub(super) fn walk(mode: &Mode, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()> {
    paging::walk(mode, mem, va, access(u), user)
        .map(mapped)
        .map_err(|_| ())
}
/// The same without writing anything (the translating thread's walks).
pub(super) fn walk_peek(
    mode: &Mode,
    mem: &PhysMem,
    va: u64,
    u: Use,
    user: bool,
) -> Result<Mapped, ()> {
    paging::walk_peek(mode, mem, va, access(u), user)
        .map(mapped)
        .map_err(|_| ())
}

/// Whether translated code can run in this state: 64-bit code, outside an interrupt shadow.
pub(super) fn translatable(st: &ArchState) -> bool {
    st.long_mode_code() && !st.interrupt_shadow
}

type V = TranslatingVcpu<X86>;

/// Before the turn's code runs: a shutdown ends the run; interrupts are taken where they can be (the
/// translated code is told whether one may be waiting that cannot be delivered now); a halted processor
/// returns.
fn before(v: &mut V, machine: &mut dyn Machine, attn: u32) -> Before {
    if v.rt.st.activity == Activity::Shutdown {
        return Before::Exit(Exit::Shutdown);
    }
    // (translated code is told when an interrupt may be waiting that could not be delivered: its next
    // `sti` is then run by the reference, which keeps the one-instruction shadow)
    if v.rt.st.rflags & rflags::IF != 0 && !v.rt.st.interrupt_shadow {
        unsafe { *v.rt.ctx32(ctx::DEFER) = 0 };
    } else if attn != 0 {
        unsafe { *v.rt.ctx32(ctx::DEFER) = 1 };
    }
    if v.rt.st.rflags & rflags::IF != 0
        && !v.rt.st.interrupt_shadow
        && let Some(vector) = machine.pending_interrupt()
    {
        machine.acknowledge_interrupt(vector);
        v.interrupts += 1;
        let mem = v.mem();
        let mut wm = WalkMem {
            mem,
            platform: machine,
        };
        let r = deliver_interrupt(&mut v.rt.st, &mut wm, vector, &mut v.own.effects);
        apply_effects(v);
        // (the handler is the entry of a function)
        v.at_call = true;
        return match step_result(v, r) {
            Ok(()) => Before::Again,
            Err(e) => Before::Exit(e),
        };
    }
    if v.rt.st.activity == Activity::Halted {
        return Before::Exit(Exit::Halted);
    }
    Before::Run
}

/// Translated code is about to run: the runtime functions reach the machine and this runtime.
fn enter(v: &mut V, machine: &mut dyn Machine) {
    v.rt.machine = unsafe { std::mem::transmute::<&mut dyn Machine, *mut dyn Machine>(machine) };
    rt::CURRENT.with(|c| c.set(&mut *v.rt));
}
/// Translated code has left.
fn leave(v: &mut V) {
    rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
    v.rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Machine;
}

/// An exception translated code raised (kept by the runtime) is delivered: `None` if there is none.
fn deliver_pending(v: &mut V, machine: &mut dyn Machine) -> Option<Result<(), Exit>> {
    let e = v.rt.pending.take()?;
    let mem = v.mem();
    let mut wm = WalkMem {
        mem,
        platform: machine,
    };
    let r = deliver_exception(&mut v.rt.st, &mut wm, e, &mut v.own.effects);
    apply_effects(v);
    v.at_call = true;
    Some(step_result(v, r))
}

/// SYSCALL (two bytes) or SYSRET to 64-bit code at RIP, run on the context block and the system state (the short path
/// goes on: `Arch::switch_level`). Not when the trap flag is set, nor at a SYSRET while an interrupt may be waiting (it
/// is delivered after the reference's), nor when the instruction faults: the reference runs it then.
/// RFLAGS as the context block holds them: its arithmetic flags made from the last operation, the others as kept.
///
/// # Safety
/// The context block is the vCPU's, in the linear memory.
unsafe fn ctx_rflags(rt: &mut rt::Runtime) -> u64 {
    unsafe {
        let arith = materialize(
            *rt.ctx32(ctx::FK),
            *rt.ctx32(ctx::FSZ),
            *rt.ctx64(ctx::FA),
            *rt.ctx64(ctx::FB),
            *rt.ctx64(ctx::FR),
            *rt.ctx64(ctx::FX),
        );
        (*rt.ctx64(ctx::RFLAGS_OTHER) & !rflags::ARITH) | (arith & rflags::ARITH)
    }
}

fn switch_level(v: &mut V, step: u32) -> bool {
    let rt = &mut *v.rt;
    // (an operating system outside the processor takes its system calls: the reference stops for them)
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if unsafe { &*rt.machine }.user_only() {
        return false;
    }
    // SAFETY: the context block is the vCPU's, in the linear memory
    unsafe {
        let flags = ctx_rflags(rt);
        if flags & rflags::TF != 0 {
            return false;
        }
        // (what the instructions read and write of the state: RCX, R11, RIP, RFLAGS; the segments and the
        // privilege level live in the system state only)
        rt.st.rflags = flags;
        rt.st.gpr[1] = *rt.ctx64(ctx::GPR + 8);
        rt.st.gpr[11] = *rt.ctx64(ctx::GPR + 8 * 11);
        let rip = *rt.ctx64(ctx::RIP);
        let done = if step == tm_engine::layout::step::SYSCALL {
            crate::sys::exc::syscall(&mut rt.st, rip.wrapping_add(2)).is_ok()
        } else {
            *rt.ctx32(ctx::DEFER) == 0 && crate::sys::exc::sysretq(&mut rt.st).is_ok()
        };
        if !done {
            return false;
        }
        *rt.ctx64(ctx::GPR + 8) = rt.st.gpr[1];
        *rt.ctx64(ctx::GPR + 8 * 11) = rt.st.gpr[11];
        *rt.ctx64(ctx::RIP) = rt.st.rip;
        *rt.ctx32(ctx::FK) = 0;
        *rt.ctx32(ctx::FSZ) = 8;
        *rt.ctx64(ctx::FR) = rt.st.rflags & rflags::ARITH;
        *rt.ctx64(ctx::RFLAGS_OTHER) = rt.st.rflags & !rflags::ARITH;
    }
    true
}

/// A SYSCALL of 64-bit code when the processor's operating system is outside it (`user_only`): what the reference
/// does for it (`step.rs`: RCX the next instruction, R11 the flags, RIP past it), on the context block, and the stop.
/// Not with the trap flag, nor in 32-bit code (the reference has them).
fn stop_for_system(v: &mut V, step: u32) -> Option<Exit> {
    let rt = &mut *v.rt;
    // SAFETY: translated code runs, so the machine is the run's (`enter`)
    if step != tm_engine::layout::step::SYSCALL || !unsafe { &*rt.machine }.user_only() {
        return None;
    }
    if !rt.st.long_mode_code() {
        return None;
    }
    // SAFETY: the context block is the vCPU's, in the linear memory
    unsafe {
        let flags = ctx_rflags(rt);
        if flags & rflags::TF != 0 {
            return None;
        }
        let next = (*rt.ctx64(ctx::RIP)).wrapping_add(2);
        let (rcx, r11) = crate::sys::exc::syscall_saves(flags, next);
        *rt.ctx64(ctx::GPR + 8 * crate::arch::gpr::RCX as u64) = rcx;
        *rt.ctx64(ctx::GPR + 8 * crate::arch::gpr::R11 as u64) = r11;
        *rt.ctx64(ctx::RIP) = next;
    }
    Some(Exit::Syscall)
}

/// One instruction by the reference (what neither translated code nor the block interpreter runs).
fn reference(v: &mut V, machine: &mut dyn Machine) -> Result<(), Exit> {
    let mem = v.mem();
    let mut wm = WalkMem {
        mem,
        platform: machine,
    };
    // (a call makes the next address the entry of a function)
    let decoded = crate::step::decode(&v.rt.st, &mut wm).ok();
    let is_call = decoded.is_some_and(|i| {
        matches!(
            i.flow_control(),
            iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
        ) && !is_terminal(&i)
    });
    v.at_call = is_call;
    let next_if_straight = decoded
        .filter(|i| i.flow_control() == iced_x86::FlowControl::Next && !is_terminal(i))
        .map(|i| i.next_ip());
    let mem = v.mem();
    let mut wm = WalkMem {
        mem,
        platform: machine,
    };
    let r = step(&mut v.rt.st, &mut wm, &mut v.own.effects);
    v.stats.interpreted += 1;
    apply_effects(v);
    // (an exception delivered by the step, or a string instruction that is not finished, goes elsewhere)
    v.straight = matches!(r, Step::Done) && next_if_straight == Some(v.rt.st.rip);
    step_result(v, r)
}

fn step_result(v: &V, r: Step) -> Result<(), Exit> {
    match r {
        Step::Done | Step::Halted => Ok(()),
        Step::Shutdown => Err(Exit::Shutdown),
        Step::Unsupported(what) => Err(Exit::Unsupported {
            pc: v.rt.st.rip,
            what,
        }),
        Step::User(stop) => Err(crate::user::exit_of(stop)),
    }
}
/// The effects the reference and the interrupt delivery reported: what became of the address translation.
fn apply_effects(v: &mut V) {
    if v.own.effects.is_empty() {
        return;
    }
    forget_pages(v);
    let mut effects = std::mem::take(&mut v.own.effects);
    for e in effects.drain(..) {
        match e {
            SysEffect::TlbFlushPage(va) => v.flush(Flush::Page(va)),
            SysEffect::TlbFlushNonGlobal => v.flush(Flush::NonGlobal),
            SysEffect::TlbFlushAll => v.flush(Flush::All),
            _ => {}
        }
    }
    v.own.effects = effects;
}
/// The key of the code at `va` as the vCPU sees it now (its physical address and the privilege level).
fn key_at(v: &V, va: u64) -> Option<Key> {
    let st = &v.rt.st;
    let cpl = level(st);
    // (the page the block interpreter is running code from)
    if v.own.page.va == va & !0xfff && v.own.page.cpl == cpl {
        return Some(Key {
            pa: v.own.page.pa | (va & 0xfff),
            cpl,
        });
    }
    let l = walk(&mode(st), &v.rt.mem, va, Use::Fetch, user(cpl)).ok()?;
    Some(Key {
        pa: l.page | (va & 0xfff),
        cpl,
    })
}
/// What the block interpreter remembers of code pages goes.
fn forget_pages(v: &mut V) {
    v.own.page.va = u64::MAX;
    v.own.interp.forget_pages();
}
/// The context block from the architectural state, before translated code runs.
fn to_ctx(v: &mut V) {
    let (rt, st) = (&*v.rt, &v.rt.st);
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
        *rt.ctx64(ctx::KGS_BASE) = st.sys.kernel_gs_base;
        *rt.ctx32(ctx::EXC) = 0;
        *rt.ctx32(ctx::STEP) = 0;
        *rt.ctx32(ctx::DEPTH) = 0;
        *rt.ctx32(ctx::CALLT) = 0;
        *rt.ctx32(ctx::JSLOT) = 0;
        *rt.ctx32(ctx::WHY) = 0;
        for k in 0..6 {
            *(rt.ctx64(ctx::SEL) as *mut u16).add(k) = st.seg[k].selector;
        }
        *rt.ctx64(ctx::CR2) = st.sys.cr2;
        std::ptr::copy_nonoverlapping(
            st.fpu.xmm.as_ptr() as *const u8,
            rt.ctx64(ctx::XMM) as *mut u8,
            256,
        );
    }
}
/// The architectural state from the context block, after translated code left.
fn from_ctx(v: &mut V) {
    let rt = &mut *v.rt;
    unsafe {
        for r in 0..16 {
            rt.st.gpr[r] = *rt.ctx64(ctx::GPR + 8 * r as u64);
        }
        rt.st.rip = *rt.ctx64(ctx::RIP);
        // (translated kernel code runs swapgs)
        rt.st.seg[seg::GS].base = *rt.ctx64(ctx::GS_BASE);
        rt.st.sys.kernel_gs_base = *rt.ctx64(ctx::KGS_BASE);
        let arith = materialize(
            *rt.ctx32(ctx::FK),
            *rt.ctx32(ctx::FSZ),
            *rt.ctx64(ctx::FA),
            *rt.ctx64(ctx::FB),
            *rt.ctx64(ctx::FR),
            *rt.ctx64(ctx::FX),
        );
        rt.st.rflags = (*rt.ctx64(ctx::RFLAGS_OTHER) & !rflags::ARITH) | (arith & rflags::ARITH);
        std::ptr::copy_nonoverlapping(
            rt.ctx64(ctx::XMM) as *const u8,
            rt.st.fpu.xmm.as_mut_ptr() as *mut u8,
            256,
        );
    }
}
fn ref_step(v: &mut V, machine: &mut dyn Machine, i: &Instruction) -> Step {
    let mut fills = std::mem::take(&mut v.own.fills);
    let r = {
        let mut tm = blocks::TableMem {
            base: v.rt.base,
            tlb: v.rt.tlb,
            walk: WalkMem {
                mem: v.mem(),
                platform: machine,
            },
            fills: &mut fills,
        };
        crate::step::step_known(&mut v.rt.st, &mut tm, i, false, &mut v.own.effects)
    };
    for (va, len, write) in fills.drain(..) {
        v.rt.tlb_fill(va, len, write);
    }
    v.own.fills = fills;
    r
}
/// The block interpreter (see `blocks.rs`): run code that is not translated from RIP on, block by block.
/// `fresh`: the dispatcher has just seen that RIP is not an entry of a translated unit. Returns how many
/// instructions were run, whether the last was a call, whether RIP is inside a line (the stage stopped for
/// another reason than a transfer of control), and what the last step said if not `Done`.
fn run_untranslated(
    v: &mut V,
    machine: &mut dyn Machine,
    fresh: bool,
) -> (u32, bool, bool, Result<(), Exit>) {
    let r = run_blocks(v, machine, fresh);
    v.own.interp.lazy.flush(&mut v.rt.st);
    v.stats.interpreted += r.0 as u64;
    let last = match r.3 {
        None => Ok(()),
        Some(s) => step_result(v, s),
    };
    (r.0, r.1, r.2, last)
}
fn run_blocks(
    v: &mut V,
    machine: &mut dyn Machine,
    mut fresh: bool,
) -> (u32, bool, bool, Option<Step>) {
    use blocks::{K, Out};
    const MOST: u32 = 256;
    let mut n = 0u32;
    let mut call = false;
    // the last instruction run transferred control: RIP is the target of something
    let mut arrived = false;
    loop {
        let st = &v.rt.st;
        if !st.long_mode_code() || st.interrupt_shadow {
            return (n, call, false, None);
        }
        if n >= MOST || v.attention().load(Ordering::Relaxed) != 0 {
            return (n, call, n > 0 && !arrived, None);
        }
        let rip = st.rip;
        let cpl = st.cpl();
        let pi = (rip >> 12) as usize & (blocks::PAGES - 1);
        if v.own.interp.pages[pi].va != rip & !0xfff || v.own.interp.pages[pi].cpl != cpl {
            let Ok(l) = paging::walk(
                &PagingMode::of(st),
                &v.rt.mem,
                rip,
                Access::Execute,
                cpl == 3,
            ) else {
                return (n, call, n > 0 && !arrived, None);
            };
            let Some(off) = v.rt.mem.locate(l.page, 4096) else {
                return (n, call, n > 0 && !arrived, None);
            };
            v.own.interp.pages[pi] = blocks::Page {
                va: rip & !0xfff,
                cpl,
                pa: l.page,
                store: off,
            };
        }
        let pg = v.own.interp.pages[pi];
        // (the dispatcher's `key_at` uses the page the block interpreter is running code from)
        v.own.page = blocks::CodePage {
            va: pg.va,
            cpl: pg.cpl,
            pa: pg.pa,
            store: pg.store,
        };
        let o = (rip & 0xfff) as usize;
        if o > 4096 - 16 {
            // (the bytes may run into the next page: the general way)
            return (n, call, n > 0 && !arrived, None);
        }
        let pa = pg.pa | o as u64;
        let slot = blocks::Interp::slot(pa, rip);
        // (the page is RAM, and a block lies inside its page)
        let at = pg.store + o as u64;
        let b = v.own.interp.table[slot];
        let valid = b.pa == pa
            && b.rip == rip
            && b.cpl == cpl
            && v.rt.mem.store_matches(
                at,
                &v.own.interp.raw[b.raw as usize..b.raw as usize + b.bytes as usize],
            );
        if !valid
            && !v
                .own
                .interp
                .build(slot, pa, rip, cpl, &v.rt.mem, at, is_sys_cached)
        {
            return (n, call, n > 0 && !arrived, None);
        }
        let b = &mut v.own.interp.table[slot];
        if arrived {
            // An arrival from inside the stage goes on without the dispatcher only at an address that is not
            // an entry of a translated unit (looked up once per change of the entries); the first and every
            // sixteenth are reported, so that the dispatcher's count of arrivals goes on.
            if b.checked != v.xl_count {
                if v.entry_of.contains_key(&Key { pa, cpl }) {
                    v.own.interp.left_unchecked += 1;
                    return (n, call, false, None);
                }
                b.checked = v.xl_count;
            }
            // (the first arrival is reported too: the dispatcher learns the targets of calls from it)
            let first = b.arrivals == 0;
            b.arrivals = b.arrivals.wrapping_add(1);
            if first || b.arrivals & 15 == 0 {
                v.heat_weight = if first { 1 } else { 16 };
                v.own.interp.reported += 1;
                return (n, call, false, None);
            }
            v.own.interp.chained += 1;
        } else if fresh {
            b.checked = v.xl_count;
        }
        fresh = false;
        let (first, nops, rip0) = (b.first as usize, b.n as usize, b.rip);
        let env = blocks::Env {
            tlb: v
                .rt
                .base
                .wrapping_add(v.rt.tlb[(cpl == 3) as usize] as usize)
                as *const rt::TlbEntry,
            mem: &v.rt.mem as *const PhysMem,
            store_at: v.rt.mem.store_at(),
            code: pg.store,
        };
        let mut k = 0usize;
        loop {
            let out = blocks::run_ops(
                &mut v.rt.st,
                &mut v.own.interp.lazy,
                &v.own.interp.ops[first..first + nops],
                k,
                usize::MAX,
                rip0,
                &env,
            );
            match out {
                Out::End => {
                    n += (nops - k) as u32;
                    v.own.interp.by_handler += (nops - k) as u64;
                    call = false;
                    arrived = false;
                    break;
                }
                Out::Taken { k: j, call: c } => {
                    n += (j - k + 1) as u32;
                    v.own.interp.by_handler += (j - k + 1) as u64;
                    call = c;
                    arrived = true;
                    break;
                }
                Out::Cut(j) => {
                    n += (j - k + 1) as u32;
                    v.own.interp.by_handler += (j - k + 1) as u64;
                    call = false;
                    arrived = false;
                    break;
                }
                Out::Paused(j) => {
                    n += (j - k) as u32;
                    v.own.interp.by_handler += (j - k) as u64;
                    if j > k {
                        call = false;
                        arrived = false;
                    }
                    k = j;
                }
                Out::Slow(j) => {
                    n += (j - k) as u32;
                    v.own.interp.by_handler += (j - k) as u64;
                    if j > k {
                        call = false;
                        arrived = false;
                    }
                    return (n, call, n > 0 && !arrived, None);
                }
                Out::Ref(j) => {
                    n += (j - k) as u32;
                    v.own.interp.by_handler += (j - k) as u64;
                    let i = v.own.interp.insns[first + j];
                    if v.own.interp.ops[first + j].kind == K::Ref {
                        v.own.interp.by_reference += 1;
                        *v.own.interp.ref_hist.entry(i.mnemonic()).or_insert(0) += 1;
                    } else {
                        v.own.interp.missed += 1;
                    }
                    v.own.interp.lazy.flush(&mut v.rt.st);
                    let r = ref_step(v, machine, &i);
                    n += 1;
                    call = matches!(
                        i.flow_control(),
                        iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
                    );
                    arrived = false;
                    let fx = !v.own.effects.is_empty();
                    if fx {
                        apply_effects(v);
                    }
                    if !matches!(r, Step::Done) {
                        return (n, call, false, Some(r));
                    }
                    if v.rt.st.rip != i.next_ip() {
                        return (n, call, false, None);
                    }
                    if fx || j + 1 >= nops || v.rt.st.interrupt_shadow || !v.rt.st.long_mode_code()
                    {
                        break;
                    }
                    k = j + 1;
                }
            }
        }
    }
}

/// The unit of the function at `orig` (with the entries `more` besides), its code read through `snap`.
pub(super) fn discover(
    snap: &Snap<X86>,
    orig: u64,
    more: &[u64],
    leaves: &dyn Fn(u64) -> bool,
) -> Option<unit::Unit> {
    let mut decode = |va: u64| -> Option<Instruction> {
        let mut buf = [0u8; 15];
        let (n, pa, second) = snap.code(va, &mut buf)?;
        let i =
            iced_x86::Decoder::with_ip(64, &buf[..n], va, iced_x86::DecoderOptions::NONE).decode();
        if i.is_invalid() {
            return None;
        }
        snap.took(va, i.len() as u64, pa, second)?;
        Some(i)
    };
    let mut read32 = |va: u64| snap.read32(va);
    unit::discover(orig, more, &mut decode, leaves, &mut read32)
}

/// The targets the unit's code calls or jumps to outside itself (sorted), and of those, the ones it calls.
pub(super) fn callees(u: &unit::Unit) -> (Vec<u64>, std::collections::HashSet<u64>) {
    let mut callees: Vec<u64> = Vec::new();
    let mut calls: std::collections::HashSet<u64> = Default::default();
    for b in &u.blocks {
        for (_, i) in &b.insns {
            use iced_x86::FlowControl as F;
            let fc = i.flow_control();
            if is_terminal(i) {
                continue;
            }
            if fc == F::Call {
                calls.insert(i.near_branch_target());
            }
            if fc == F::Call
                || (matches!(fc, F::UnconditionalBranch | F::ConditionalBranch)
                    && !u.index.contains_key(&i.near_branch_target()))
            {
                callees.push(i.near_branch_target());
            }
        }
    }
    callees.sort_unstable();
    callees.dedup();
    (callees, calls)
}

/// The unit's wasm: its entries settled, the table of its entries for indirect jumps (with the targets of
/// up to four tables of the guest it jumps through), the stack plan's marks, the function emitted.
#[allow(clippy::too_many_arguments)]
pub(super) fn lower(
    u: &mut unit::Unit,
    snap: &Snap<X86>,
    level: u8,
    slot: u32,
    tbase: u32,
    cbase: u64,
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(rt::Op) -> u32,
    guest64: bool,
) -> (emit::Emitted, Option<(EntryTable, Vec<(u32, u32)>)>) {
    tm_engine::unit::settle_entries(&unit::X64, u);
    let mut table = u
        .has_indirect_jump
        .then(|| EntryTable::plan(&u.entries, u.lo));
    let mut gotos: Vec<u64> = Vec::new();
    if let Some((_, cells)) = table.as_mut() {
        use iced_x86::{Mnemonic, OpKind, Register};
        for b in &u.blocks {
            let Some((_, i)) = b.insns.last() else { continue };
            if i.mnemonic() != Mnemonic::Jmp
                || i.op0_kind() != OpKind::Memory
                || i.memory_base() != Register::None
                || i.memory_index() == Register::None
                || i.memory_index_scale() != 8
            {
                continue;
            }
            let t = i.memory_displacement64();
            if gotos.contains(&t) || gotos.len() >= 4 {
                continue;
            }
            if !snap.table(t, 8 * 256) {
                continue;
            }
            for k in 0..256u64 {
                let target = match (snap.read32(t + 8 * k), snap.read32(t + 8 * k + 4)) {
                    (Some(lo), Some(hi)) => {
                        ((hi as u64) << 32 | lo as u64).wrapping_sub(snap.delta)
                    }
                    _ => u64::MAX,
                };
                cells.push((u.entry_index(target).unwrap_or(u32::MAX), 0));
            }
            gotos.push(t);
        }
    }
    if level == 3
        && let (Some((t, cells)), Some(off)) =
            (table.as_mut(), emit::entries_off_plan(u, &is_terminal))
    {
        let hashed = t.mask as usize + 1;
        for (n, c) in cells.iter_mut().enumerate() {
            if n < hashed {
                if c.0 != u32::MAX && off[c.1 as usize] {
                    c.1 |= 1 << 31;
                }
            } else if c.0 != u32::MAX && off[c.0 as usize] {
                c.0 |= 1 << 31;
            }
        }
    }
    let out = emit::emit(
        u,
        &is_terminal,
        level == 3,
        slot,
        tbase,
        table.as_ref().map(|t| t.0),
        &gotos,
        slot_for,
        op_index,
        cbase,
        guest64,
    );
    (out, table)
}

/// x86-64, for the dispatcher.
pub struct X86;

impl Arch for X86 {
    type Isa = crate::X86_64;
    type Rt = rt::Runtime;
    type Own = Own;
    type Op = rt::Op;
    type Mode = Mode;
    type Unit = unit::Unit;
    type Emitted = emit::Emitted;
    type Table = EntryTable;
    const PC: u64 = ctx::RIP;
    const COMPILE_AHEAD: bool = true;

    fn new_rt(core: Core<X86>, st: ArchState) -> Box<rt::Runtime> {
        new_rt(core, st)
    }
    fn state(rt: &rt::Runtime) -> &ArchState {
        &rt.st
    }
    fn state_mut(rt: &mut rt::Runtime) -> &mut ArchState {
        &mut rt.st
    }
    fn pc(st: &ArchState) -> u64 {
        st.rip
    }
    fn new_own(cpus: usize) -> Own {
        Own::new(cpus)
    }
    fn mode(st: &ArchState) -> Mode {
        mode(st)
    }
    fn level(st: &ArchState) -> u8 {
        level(st)
    }
    fn user(level: u8) -> bool {
        user(level)
    }
    fn walk(mode: &Mode, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()> {
        walk(mode, mem, va, u, user)
    }
    fn walk_peek(mode: &Mode, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()> {
        walk_peek(mode, mem, va, u, user)
    }
    fn translatable(st: &ArchState) -> bool {
        translatable(st)
    }
    fn to_ctx(v: &mut V) {
        to_ctx(v)
    }
    fn from_ctx(v: &mut V) {
        from_ctx(v)
    }
    fn key_at(v: &V, va: u64) -> Option<Key> {
        key_at(v, va)
    }
    fn forget_pages(v: &mut V) {
        forget_pages(v)
    }
    fn before(v: &mut V, machine: &mut (dyn Machine + '_), attn: u32) -> Before {
        before(v, machine, attn)
    }
    fn enter(v: &mut V, machine: &mut (dyn Machine + '_)) {
        enter(v, machine)
    }
    fn leave(v: &mut V) {
        leave(v)
    }
    fn deliver_pending(v: &mut V, machine: &mut (dyn Machine + '_)) -> Option<Result<(), Exit>> {
        deliver_pending(v, machine)
    }
    fn reference(v: &mut V, machine: &mut (dyn Machine + '_)) -> Result<(), Exit> {
        reference(v, machine)
    }
    fn stop_for_system(v: &mut V, step: u32) -> Option<Exit> {
        stop_for_system(v, step)
    }
    fn switch_level(v: &mut V, step: u32) -> bool {
        switch_level(v, step)
    }
    fn own_bytes(own: &Own) -> u64 {
        let i = &own.interp;
        (i.table.capacity() * std::mem::size_of::<blocks::Block>()
            + i.ops.capacity() * std::mem::size_of::<blocks::Op>()
            + i.insns.capacity() * std::mem::size_of::<Instruction>()
            + i.raw.capacity()) as u64
    }
    fn run_untranslated(
        v: &mut V,
        machine: &mut (dyn Machine + '_),
        fresh: bool,
    ) -> (u32, bool, bool, Result<(), Exit>) {
        run_untranslated(v, machine, fresh)
    }
    fn discover(
        snap: &Snap<X86>,
        orig: u64,
        more: &[u64],
        leaves: &dyn Fn(u64) -> bool,
    ) -> Option<unit::Unit> {
        discover(snap, orig, more, leaves)
    }
    fn facts(u: &unit::Unit) -> (Vec<u64>, u64, u64, u32) {
        (u.entries.clone(), u.lo, u.hi, u.insns as u32)
    }
    fn callees(u: &unit::Unit) -> (Vec<u64>, std::collections::HashSet<u64>) {
        callees(u)
    }
    fn lower(
        u: &mut unit::Unit,
        snap: &Snap<X86>,
        level: u8,
        slot: u32,
        tbase: u32,
        cbase: u64,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        op_index: &mut dyn FnMut(rt::Op) -> u32,
        guest64: bool,
    ) -> (emit::Emitted, Option<(EntryTable, Vec<(u32, u32)>)>) {
        lower(
            u, snap, level, slot, tbase, cbase, slot_for, op_index, guest64,
        )
    }
    fn size(e: &emit::Emitted) -> usize {
        e.body.len()
    }
    fn over(e: &emit::Emitted) -> bool {
        e.over
    }
    fn module(fns: &[&emit::Emitted], m: Memories) -> Vec<u8> {
        emit::module(fns, m)
    }
    fn glue_modules(m: Memories) -> Vec<(u32, Vec<u8>)> {
        emit::glue_modules(m)
    }
    fn runtime() -> Vec<tm_engine::host::RtFn> {
        rt::runtime()
    }
}
