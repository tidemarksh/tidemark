//! What the dispatcher needs of x86: the context block from and to the architectural state, the first stage (the
//! interpreter of decoded blocks, with the reference for what it does not decode), the effects of system
//! instructions on the address translation.

use std::sync::atomic::Ordering;

use iced_x86::Instruction;
use tm_engine_api::PhysMem;

use super::rt::{self, ctx};
use super::{Before, Flush, Key, Mapped, Snap, Use, WarmVcpu, blocks, emit, first, unit};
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
use tm_engine_api::Exit;

/// What a vCPU keeps for x86: the first stage (the page it runs code from, the decoded blocks) and the effects of
/// system instructions not applied yet.
pub(super) struct Own {
    pub(super) warm: first::Warm,
    pub(super) interp: blocks::Interp,
    pub(super) effects: Vec<SysEffect>,
}

impl Own {
    /// `cpus`: the machine's processors (the decoded blocks' room is shared out above 8).
    pub(super) fn new(cpus: usize) -> Own {
        Own {
            warm: first::Warm::new(),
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
pub(super) fn new_rt(core: rt::Core, st: ArchState) -> Box<rt::Runtime> {
    Box::new(rt::Runtime {
        core,
        st,
        machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Machine,
        pending: None,
        tlb_mode: None,
        last_leaf: None,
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
    // (form I: cli and sti are translated; in user code, and where an interrupt waits, the unit still leaves them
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

impl WarmVcpu {
    /// Before the turn's code runs: a shutdown ends the run; interrupts are taken where they can be (form I: the
    /// translated code is told whether one may be waiting that cannot be delivered now); a halted processor
    /// returns.
    pub(super) fn before(&mut self, machine: &mut dyn Machine, attn: u32) -> Before {
        if self.rt.st.activity == Activity::Shutdown {
            return Before::Exit(Exit::Shutdown);
        }
        // (form I: translated code is told when an interrupt may be waiting that could not be delivered: its next
        // `sti` is then run by the reference, which keeps the one-instruction shadow)
        if self.rt.st.rflags & rflags::IF != 0 && !self.rt.st.interrupt_shadow {
            unsafe { *self.rt.ctx32(ctx::DEFER) = 0 };
        } else if attn != 0 {
            unsafe { *self.rt.ctx32(ctx::DEFER) = 1 };
        }
        if self.rt.st.rflags & rflags::IF != 0 && !self.rt.st.interrupt_shadow {
            if let Some(v) = machine.pending_interrupt() {
                machine.acknowledge_interrupt(v);
                self.interrupts += 1;
                let mem = self.mem();
                let mut wm = WalkMem {
                    mem,
                    platform: machine,
                };
                let r = deliver_interrupt(&mut self.rt.st, &mut wm, v, &mut self.own.effects);
                self.apply_effects();
                // (the handler is the entry of a function)
                self.at_call = true;
                return match self.step_result(r) {
                    Ok(()) => Before::Again,
                    Err(e) => Before::Exit(e),
                };
            }
        }
        if self.rt.st.activity == Activity::Halted {
            return Before::Exit(Exit::Halted);
        }
        Before::Run
    }

    /// Translated code is about to run: the runtime functions reach the machine and this runtime.
    pub(super) fn enter(&mut self, machine: &mut dyn Machine) {
        self.rt.machine =
            unsafe { std::mem::transmute::<&mut dyn Machine, *mut dyn Machine>(machine) };
        rt::CURRENT.with(|c| c.set(&mut *self.rt));
    }
    /// Translated code has left.
    pub(super) fn leave(&mut self) {
        rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
        self.rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Machine;
    }

    /// An exception translated code raised (kept by the runtime) is delivered: `None` if there is none.
    pub(super) fn deliver_pending(
        &mut self,
        machine: &mut dyn Machine,
    ) -> Option<Result<(), Exit>> {
        let e = self.rt.pending.take()?;
        let mem = self.mem();
        let mut wm = WalkMem {
            mem,
            platform: machine,
        };
        let r = deliver_exception(&mut self.rt.st, &mut wm, e, &mut self.own.effects);
        self.apply_effects();
        self.at_call = true;
        Some(self.step_result(r))
    }

    /// One instruction by the reference (what neither translated code nor the first stage runs).
    pub(super) fn reference(&mut self, machine: &mut dyn Machine) -> Result<(), Exit> {
        let mem = self.mem();
        let mut wm = WalkMem {
            mem,
            platform: machine,
        };
        // (a call makes the next address the entry of a function)
        let decoded = crate::step::decode(&self.rt.st, &mut wm).ok();
        let is_call = decoded.is_some_and(|i| {
            matches!(
                i.flow_control(),
                iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
            ) && !is_terminal(&i)
        });
        self.at_call = is_call;
        let next_if_straight = decoded
            .filter(|i| i.flow_control() == iced_x86::FlowControl::Next && !is_terminal(i))
            .map(|i| i.next_ip());
        let mem = self.mem();
        let mut wm = WalkMem {
            mem,
            platform: machine,
        };
        let r = step(&mut self.rt.st, &mut wm, &mut self.own.effects);
        self.stats.interpreted += 1;
        self.apply_effects();
        // (an exception delivered by the step, or a string instruction that is not finished, goes elsewhere)
        self.straight = matches!(r, Step::Done) && next_if_straight == Some(self.rt.st.rip);
        self.step_result(r)
    }

    fn step_result(&self, r: Step) -> Result<(), Exit> {
        match r {
            Step::Done | Step::Halted => Ok(()),
            Step::Shutdown => Err(Exit::Shutdown),
            Step::Unsupported(what) => Err(Exit::Unsupported {
                pc: self.rt.st.rip,
                what,
            }),
        }
    }
    /// The effects the reference and the interrupt delivery reported: what became of the address translation.
    pub(super) fn apply_effects(&mut self) {
        if self.own.effects.is_empty() {
            return;
        }
        self.forget_pages();
        let mut effects = std::mem::take(&mut self.own.effects);
        for e in effects.drain(..) {
            match e {
                SysEffect::TlbFlushPage(va) => self.flush(Flush::Page(va)),
                SysEffect::TlbFlushNonGlobal => self.flush(Flush::NonGlobal),
                SysEffect::TlbFlushAll => self.flush(Flush::All),
                _ => {}
            }
        }
        self.own.effects = effects;
    }
    /// The key of the code at `va` as the vCPU sees it now (its physical address and the privilege level).
    pub(super) fn key_at(&self, va: u64) -> Option<Key> {
        let st = &self.rt.st;
        let cpl = level(st);
        // (the page the first stage is running code from)
        if self.own.warm.page.va == va & !0xfff && self.own.warm.page.cpl == cpl {
            return Some(Key {
                pa: self.own.warm.page.pa | (va & 0xfff),
                cpl,
            });
        }
        let l = walk(&mode(st), &self.rt.mem, va, Use::Fetch, user(cpl)).ok()?;
        Some(Key {
            pa: l.page | (va & 0xfff),
            cpl,
        })
    }
    /// What the first stage remembers of code pages goes.
    pub(super) fn forget_pages(&mut self) {
        self.own.warm.page.va = u64::MAX;
        self.own.interp.forget_pages();
    }
    /// The context block from the architectural state, before translated code runs.
    pub(super) fn to_ctx(&mut self) {
        let (rt, st) = (&*self.rt, &self.rt.st);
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
    pub(super) fn from_ctx(&mut self) {
        let rt = &mut *self.rt;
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
            rt.st.rflags =
                (*rt.ctx64(ctx::RFLAGS_OTHER) & !rflags::ARITH) | (arith & rflags::ARITH);
            std::ptr::copy_nonoverlapping(
                rt.ctx64(ctx::XMM) as *const u8,
                rt.st.fpu.xmm.as_mut_ptr() as *mut u8,
                256,
            );
        }
    }
    pub(super) fn ref_step(&mut self, machine: &mut dyn Machine, i: &Instruction) -> Step {
        let mut fills = std::mem::take(&mut self.own.warm.fills);
        let r = {
            let mut tm = first::TableMem {
                base: self.rt.base,
                tlb: self.rt.tlb,
                walk: WalkMem {
                    mem: self.mem(),
                    platform: machine,
                },
                fills: &mut fills,
            };
            crate::step::step_known(&mut self.rt.st, &mut tm, i, false, &mut self.own.effects)
        };
        for (va, len, write) in fills.drain(..) {
            self.rt.tlb_fill(va, len, write);
        }
        self.own.warm.fills = fills;
        r
    }
    /// The first stage (form C1, see `interp.rs`): run code that is not translated from RIP on, block by block.
    /// `fresh`: the dispatcher has just seen that RIP is not an entry of a translated unit. Returns how many
    /// instructions were run, whether the last was a call, whether RIP is inside a line (the stage stopped for
    /// another reason than a transfer of control), and what the last step said if not `Done`.
    pub(super) fn warm_run(
        &mut self,
        machine: &mut dyn Machine,
        fresh: bool,
    ) -> (u32, bool, bool, Result<(), Exit>) {
        let r = self.warm_blocks(machine, fresh);
        self.own.interp.lazy.flush(&mut self.rt.st);
        self.stats.interpreted += r.0 as u64;
        let last = match r.3 {
            None => Ok(()),
            Some(s) => self.step_result(s),
        };
        (r.0, r.1, r.2, last)
    }
    pub(super) fn warm_blocks(
        &mut self,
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
            let st = &self.rt.st;
            if !st.long_mode_code() || st.interrupt_shadow {
                return (n, call, false, None);
            }
            if n >= MOST || self.attention().load(Ordering::Relaxed) != 0 {
                return (n, call, n > 0 && !arrived, None);
            }
            let rip = st.rip;
            let cpl = st.cpl();
            let pi = (rip >> 12) as usize & (blocks::PAGES - 1);
            if self.own.interp.pages[pi].va != rip & !0xfff || self.own.interp.pages[pi].cpl != cpl
            {
                let Ok(l) = paging::walk(
                    &PagingMode::of(st),
                    &self.rt.mem,
                    rip,
                    Access::Execute,
                    cpl == 3,
                ) else {
                    return (n, call, n > 0 && !arrived, None);
                };
                let Some(off) = self.rt.mem.locate(l.page, 4096) else {
                    return (n, call, n > 0 && !arrived, None);
                };
                self.own.interp.pages[pi] = blocks::Page {
                    va: rip & !0xfff,
                    cpl,
                    pa: l.page,
                    store: off,
                };
            }
            let pg = self.own.interp.pages[pi];
            // (the dispatcher's `key_at` uses the page the first stage is running code from)
            self.own.warm.page = first::CodePage {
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
            let b = self.own.interp.table[slot];
            let valid = b.pa == pa
                && b.rip == rip
                && b.cpl == cpl
                && self.rt.mem.store_matches(
                    at,
                    &self.own.interp.raw[b.raw as usize..b.raw as usize + b.bytes as usize],
                );
            if !valid {
                if !self
                    .own
                    .interp
                    .build(slot, pa, rip, cpl, &self.rt.mem, at, is_sys_cached)
                {
                    return (n, call, n > 0 && !arrived, None);
                }
            }
            let b = &mut self.own.interp.table[slot];
            if arrived {
                // An arrival from inside the stage goes on without the dispatcher only at an address that is not
                // an entry of a translated unit (looked up once per change of the entries); the first and every
                // sixteenth are reported, so that the dispatcher's count of arrivals goes on.
                if b.checked != self.xl_count {
                    if self.entry_of.contains_key(&Key { pa, cpl }) {
                        self.own.interp.left_unchecked += 1;
                        return (n, call, false, None);
                    }
                    b.checked = self.xl_count;
                }
                // (the first arrival is reported too: the dispatcher learns the targets of calls from it)
                let first = b.arrivals == 0;
                b.arrivals = b.arrivals.wrapping_add(1);
                if first || b.arrivals & 15 == 0 {
                    self.heat_weight = if first { 1 } else { 16 };
                    self.own.interp.reported += 1;
                    return (n, call, false, None);
                }
                self.own.interp.chained += 1;
            } else if fresh {
                b.checked = self.xl_count;
            }
            fresh = false;
            let (first, nops, rip0) = (b.first as usize, b.n as usize, b.rip);
            let env = blocks::Env {
                tlb: self
                    .rt
                    .base
                    .wrapping_add(self.rt.tlb[(cpl == 3) as usize] as usize)
                    as *const rt::TlbEntry,
                mem: &self.rt.mem as *const PhysMem,
                store_at: self.rt.mem.store_at(),
                code: pg.store,
            };
            let mut k = 0usize;
            loop {
                let out = blocks::run_ops(
                    &mut self.rt.st,
                    &mut self.own.interp.lazy,
                    &self.own.interp.ops[first..first + nops],
                    k,
                    usize::MAX,
                    rip0,
                    &env,
                );
                match out {
                    Out::End => {
                        n += (nops - k) as u32;
                        self.own.interp.by_handler += (nops - k) as u64;
                        call = false;
                        arrived = false;
                        break;
                    }
                    Out::Taken { k: j, call: c } => {
                        n += (j - k + 1) as u32;
                        self.own.interp.by_handler += (j - k + 1) as u64;
                        call = c;
                        arrived = true;
                        self.own.warm.lines += 1;
                        break;
                    }
                    Out::Cut(j) => {
                        n += (j - k + 1) as u32;
                        self.own.interp.by_handler += (j - k + 1) as u64;
                        call = false;
                        arrived = false;
                        break;
                    }
                    Out::Paused(j) => {
                        n += (j - k) as u32;
                        self.own.interp.by_handler += (j - k) as u64;
                        if j > k {
                            call = false;
                            arrived = false;
                        }
                        k = j;
                    }
                    Out::Slow(j) => {
                        n += (j - k) as u32;
                        self.own.interp.by_handler += (j - k) as u64;
                        if j > k {
                            call = false;
                            arrived = false;
                        }
                        return (n, call, n > 0 && !arrived, None);
                    }
                    Out::Ref(j) => {
                        n += (j - k) as u32;
                        self.own.interp.by_handler += (j - k) as u64;
                        let i = self.own.interp.insns[first + j];
                        if self.own.interp.ops[first + j].kind == K::Ref {
                            self.own.interp.by_reference += 1;
                            *self.own.interp.ref_hist.entry(i.mnemonic()).or_insert(0) += 1;
                        } else {
                            self.own.interp.missed += 1;
                        }
                        self.own.interp.lazy.flush(&mut self.rt.st);
                        let r = self.ref_step(machine, &i);
                        n += 1;
                        call = matches!(
                            i.flow_control(),
                            iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
                        );
                        arrived = false;
                        let fx = !self.own.effects.is_empty();
                        if fx {
                            self.apply_effects();
                        }
                        if !matches!(r, Step::Done) {
                            return (n, call, false, Some(r));
                        }
                        if self.rt.st.rip != i.next_ip() {
                            self.own.warm.lines += 1;
                            return (n, call, false, None);
                        }
                        if fx
                            || j + 1 >= nops
                            || self.rt.st.interrupt_shadow
                            || !self.rt.st.long_mode_code()
                        {
                            break;
                        }
                        k = j + 1;
                    }
                }
            }
        }
    }
}

/// The unit of the function at `orig` (with the entries `more` besides), its code read through `snap`.
pub(super) fn discover(
    snap: &Snap,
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
    unit::discover(orig, more, &mut decode, &is_terminal, leaves, &mut read32)
}

/// The targets the unit's code calls or jumps to outside itself (sorted), and of those, the ones it calls.
pub(super) fn callees(u: &unit::Unit) -> (Vec<u64>, std::collections::HashSet<u64>) {
    let mut callees: Vec<u64> = Vec::new();
    let mut calls: std::collections::HashSet<u64> = Default::default();
    for b in &u.blocks {
        for i in &b.insns {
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

/// The unit's wasm: its entries settled, the table of its entries for indirect jumps (form T: with the targets of
/// up to four tables of the guest it jumps through), the stack plan's marks (form M3), the function emitted.
#[allow(clippy::too_many_arguments)]
pub(super) fn lower(
    u: &mut unit::Unit,
    snap: &Snap,
    level: u8,
    slot: u32,
    tbase: u32,
    cbase: u64,
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(rt::Op) -> u32,
) -> (emit::Emitted, Option<(emit::EntryTable, Vec<(u32, u32)>)>) {
    emit::settle_entries(u, &is_terminal);
    let mut table = u
        .has_indirect_jump
        .then(|| emit::EntryTable::plan(&u.entries, u.lo));
    let mut gotos: Vec<u64> = Vec::new();
    if let Some((_, cells)) = table.as_mut() {
        use iced_x86::{Mnemonic, OpKind, Register};
        for b in &u.blocks {
            let Some(i) = b.insns.last() else { continue };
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
    if level == 3 {
        if let (Some((t, cells)), Some(off)) =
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
    );
    (out, table)
}
