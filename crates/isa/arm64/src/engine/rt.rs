//! What arm64's translated code shares with the engine: its words in the context block, the record of the last
//! flag-setting operation, and the runtime functions translated code calls for what it does not do inline (memory
//! accesses that need the page tables or a device, the exclusive monitor, the flags of a record, the unit of an
//! indirect call).
//!
//! The functions are exported from the browser module as `rta_*` (x86's are `rt_*`: both instruction sets' engines
//! are linked into each module).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use tm_engine::tlb::TlbTables;
use tm_engine_api::PhysMem;

use super::tlb::{Tlb, TlbMem};
use crate::arch::{ArchState, nzcv};
use crate::exc::{Exception, Fault, FaultKind};
use crate::mem::{Memory, Priv};
use crate::mmu::{Access, translate};
use crate::platform::Platform;

pub use tm_engine::layout::{
    ATTN_CHECK, ATTN_STOP, BLOCK_BYTES, CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF,
    MAX_SLOTS, TLB_BYTES, TLB_OFF, why,
};

/// What the vCPUs of the arm64 engine share (no operation list).
pub type World = tm_engine::world::World<()>;

/// Offsets in the context block (one per vCPU, in linear memory): arm64's own words after the shared ones.
pub mod ctx {
    pub use tm_engine::layout::ctx::*;
    /// X0..X30
    pub const X: u64 = OWN;
    /// the stack pointer in use
    pub const SP: u64 = X + 31 * 8;
    pub const PC: u64 = SP + 8;
    /// the flags record: its kind (u32, `fk`), and a, b, r (u64 each)
    pub const FK: u64 = PC + 8;
    pub const FA: u64 = FK + 8;
    pub const FB: u64 = FA + 8;
    pub const FR: u64 = FB + 8;
    /// system registers translated code reads (and does not change): copied in before it runs
    pub const SP_EL0: u64 = FR + 8;
    pub const TPIDR_EL0: u64 = SP_EL0 + 8;
    pub const TPIDRRO_EL0: u64 = TPIDR_EL0 + 8;
    pub const TPIDR_EL1: u64 = TPIDRRO_EL0 + 8;
    pub const DAIF: u64 = TPIDR_EL1 + 8;
    pub const END: u64 = DAIF + 8;
}
const _: () = assert!(ctx::END <= TLB_OFF);

/// The kinds of the flags record: the flags are worked out from it when they are needed.
pub mod fk {
    /// `r` holds NZCV (bits 31..28)
    pub const NZCV: u32 = 0;
    /// `r = a + b` (ADDS, CMN)
    pub const ADD32: u32 = 1;
    pub const ADD64: u32 = 2;
    /// `r = a - b` (SUBS, CMP)
    pub const SUB32: u32 = 3;
    pub const SUB64: u32 = 4;
    /// N and Z of `r`, C and V clear (ANDS, TST)
    pub const LOGIC32: u32 = 5;
    pub const LOGIC64: u32 = 6;
}

/// The NZCV (bits 31..28) a flags record stands for.
pub fn materialize(kind: u32, a: u64, b: u64, r: u64) -> u32 {
    use crate::exec::add_with_flags;
    use crate::ops::W;
    let logic = |w: W| {
        let r = r & w.mask();
        let mut f = 0;
        if r >> (w.bits() - 1) & 1 != 0 {
            f |= nzcv::N;
        }
        if r == 0 {
            f |= nzcv::Z;
        }
        f
    };
    match kind {
        fk::ADD32 => add_with_flags(W::W32, a, b, 0).1,
        fk::ADD64 => add_with_flags(W::W64, a, b, 0).1,
        fk::SUB32 => add_with_flags(W::W32, a, !b, 1).1,
        fk::SUB64 => add_with_flags(W::W64, a, !b, 1).1,
        fk::LOGIC32 => logic(W::W32),
        fk::LOGIC64 => logic(W::W64),
        _ => r as u32 & 0xf000_0000,
    }
}

/// What the runtime functions work on while translated code runs. One per vCPU; the engine points [`CURRENT`] at
/// it around a call into translated code.
pub struct Runtime {
    pub mem: PhysMem,
    pub world: Arc<World>,
    pub me: usize,
    /// base of the linear memory in this process
    pub base: *mut u8,
    /// offset of the context block
    pub ctx: u64,
    /// The architectural state. While translated code runs, only what it cannot change is current here (the
    /// system registers, the exception level, the exclusive monitor): what the memory accesses need.
    pub st: ArchState,
    pub machine: *mut dyn Platform,
    /// the exception an instruction raised (the context's EXC word is 1)
    pub pending: Option<Exception>,
    /// physical pages that hold translated code: the units on each, with the bytes of the page they cover
    pub code_pages: HashMap<u64, Vec<(u32, u16, u16)>>,
    /// the unit translated most recently for a function entry, by the physical address of its entry and the
    /// exception level, with the virtual address the entry had when the unit was made
    pub by_pa: tm_engine::hash::FastMap<(u64, u8), (u32, u64)>,
    /// units whose code was written since the dispatcher last looked
    pub dirty_units: Vec<u32>,
    /// the translations translated code reads inline (EL1, EL0)
    pub tlb: TlbTables,
    /// the translations the reference and the slow paths remember
    pub ref_tlb: Tlb,
    /// offsets of the tables of indirect call targets (EL1, EL0), and the table index of slot 0
    pub calls: [u64; 2],
    pub tbase: u32,
}

thread_local! {
    /// The runtime of the vCPU whose translated code is running on this thread.
    pub static CURRENT: Cell<*mut Runtime> = const { Cell::new(std::ptr::null_mut()) };
}

fn rt() -> &'static mut Runtime {
    let p = CURRENT.with(|c| c.get());
    assert!(!p.is_null(), "a runtime function was called outside a run");
    // SAFETY: the engine sets the pointer to the vCPU's runtime for the duration of a call into translated code,
    // on the thread that makes the call, and nothing else touches the runtime meanwhile.
    unsafe { &mut *p }
}

/// (only to give a null machine pointer a type)
pub struct NoMachine;
impl Platform for NoMachine {
    fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _: u64, _: u32, _: u64) {}
    fn sysreg_read(&mut self, _: crate::platform::SysReg) -> Option<u64> {
        None
    }
    fn sysreg_write(&mut self, _: crate::platform::SysReg, _: u64) -> Option<()> {
        None
    }
    fn call(
        &mut self,
        _: crate::platform::Call,
        _: u16,
        _: &mut [u64; 31],
    ) -> crate::platform::CallOutcome {
        crate::platform::CallOutcome::Undefined
    }
    fn irq_pending(&mut self) -> bool {
        false
    }
    fn fiq_pending(&mut self) -> bool {
        false
    }
}

impl Runtime {
    pub fn ctx32(&self, off: u64) -> *mut u32 {
        // SAFETY (of later uses): the context block lies inside the linear memory
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u32
    }
    pub fn ctx64(&self, off: u64) -> *mut u64 {
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u64
    }
    fn raise(&mut self, e: Exception) {
        self.pending = Some(e);
        unsafe { *self.ctx32(ctx::EXC) = 1 };
    }
    fn fault(&mut self, f: Fault) {
        let e = Exception::from_fault(f, self.st.pstate.el);
        self.raise(e);
    }
    pub fn machine(&mut self) -> &mut dyn Platform {
        // SAFETY: set by the engine for the duration of the run
        unsafe { &mut *self.machine }
    }

    /// Forget every remembered translation: the inline tables and the reference's.
    pub fn flush_translations(&mut self) {
        self.tlb.flush();
        self.ref_tlb.flush();
    }

    /// Run `f` on the guest memory as the reference sees it (the machine for the devices); the writes it makes
    /// to pages with translated code are noted afterwards. Returns what `f` returned and whether code was written.
    pub fn with_memory<R>(
        &mut self,
        machine: &mut dyn Platform,
        f: impl FnOnce(&mut TlbMem, &mut ArchState) -> R,
    ) -> (R, bool) {
        let code: RefCell<Vec<(u64, u64)>> = RefCell::new(Vec::new());
        // (the fields are borrowed apart, not cloned: an Arc's count is a locked increment and decrement)
        let r = {
            let world = &self.world;
            let note = |pa: u64, len: u64| {
                if world.is_code(pa & !0xfff) {
                    code.borrow_mut().push((pa, len));
                }
            };
            let mut m = TlbMem {
                mem: &self.mem,
                platform: machine,
                tlb: &mut self.ref_tlb,
                written: Some(&note),
            };
            f(&mut m, &mut self.st)
        };
        let mut any = false;
        for (pa, len) in code.into_inner() {
            any |= self.code_written(pa, len);
            self.world.tell(Some(self.me), pa, len);
        }
        (r, any)
    }

    /// Note the units whose code overlaps a write of `len` bytes at `pa` (inside one page). True if there are any.
    pub fn code_written(&mut self, pa: u64, len: u64) -> bool {
        let Some(units) = self.code_pages.get(&(pa & !0xfff)) else {
            return false;
        };
        let (lo, hi) = (pa & 0xfff, (pa & 0xfff) + len);
        let mut any = false;
        for &(slot, first, end) in units {
            if lo < end as u64 && (first as u64) < hi {
                self.dirty_units.push(slot);
                any = true;
            }
        }
        any
    }

    /// Whatever is remembered that lets the physical page `pa` be written directly is forgotten (the page holds
    /// translated code from now on).
    pub fn tlb_unwrite(&mut self, pa: u64) {
        let Some(off) = self.mem.locate(pa & !0xfff, 4096) else {
            return;
        };
        let in_memory = (self.mem.host_ptr() as u64).wrapping_sub(self.base as u64) + off;
        self.tlb.unwrite(in_memory);
    }

    /// After an access of `size` bytes at `va` that succeeded: remember its page for translated code, if it is RAM
    /// of normal memory and the access stays inside it (a write: if the page holds no translated code). A device
    /// was reached otherwise: the interrupts may have changed.
    fn remember(&mut self, va: u64, size: u32, write: bool, p: Priv) {
        if (va & 0xfff) + size as u64 > 4096 {
            return;
        }
        let machine = self.machine;
        let (hit, _) = self.with_memory(unsafe { &mut *machine }, |m, st| {
            m.page(st, crate::mmu::untag(st, va), write, p)
        });
        match hit {
            Ok(h) if !h.device && h.ram.is_some() => {
                let ram = h.ram.unwrap() & !0xfff;
                let in_memory = (self.mem.host_ptr() as u64).wrapping_sub(self.base as u64) + ram;
                let user = self.st.pstate.el == 0 || p == Priv::Unprivileged;
                let code = self.world.is_code(h.pa & !0xfff);
                self.tlb.fill(user, va, in_memory, write && !code);
            }
            _ => unsafe { *self.ctx32(ctx::ATTN) |= ATTN_CHECK },
        }
    }

    /// A load or store by translated code that did not find its page in the inline tables.
    fn access(&mut self, va: u64, buf: &mut [u8], write: bool, p: Priv) -> bool {
        let machine = self.machine;
        let (r, code) = self.with_memory(unsafe { &mut *machine }, |m, st| {
            if write {
                m.write(st, va, buf, p)
            } else {
                m.read(st, va, buf, p)
            }
        });
        match r {
            Ok(()) => {
                if code && unsafe { *self.ctx32(ctx::EXC) } == 0 {
                    // code this vCPU runs was written: leave after this instruction
                    unsafe { *self.ctx32(ctx::EXC) = 2 };
                }
                self.remember(va, buf.len() as u32, write, p);
                true
            }
            Err(f) => {
                self.fault(f);
                false
            }
        }
    }
}

/// `flags` of a load or store: the size in bytes, and bit 8: checked as EL0's (LDTR, STTR).
fn priv_of(flags: u32) -> Priv {
    if flags & 0x100 != 0 {
        Priv::Unprivileged
    } else {
        Priv::Current
    }
}

/// Load `flags & 0xff` bytes, zero-extended.
#[unsafe(no_mangle)]
pub extern "C" fn rta_load(addr: u64, flags: u32) -> u64 {
    let r = rt();
    let size = (flags & 0xff) as usize;
    let mut b = [0u8; 8];
    if !r.access(addr, &mut b[..size], false, priv_of(flags)) {
        return 0;
    }
    u64::from_le_bytes(b)
}

/// Store the low `flags & 0xff` bytes of `value`.
#[unsafe(no_mangle)]
pub extern "C" fn rta_store(addr: u64, flags: u32, value: u64) {
    let r = rt();
    let size = (flags & 0xff) as usize;
    let mut b = value.to_le_bytes();
    r.access(addr, &mut b[..size], true, priv_of(flags));
}

/// The NZCV of a flags record.
#[unsafe(no_mangle)]
pub extern "C" fn rta_flags(kind: u32, a: u64, b: u64, r: u64) -> u64 {
    materialize(kind, a, b, r) as u64
}

/// The slot of the unit of the function at `va` (the target of an indirect call), whose code is now at its
/// original place plus the delta it writes to the context; or -1 if there is none now.
#[unsafe(no_mangle)]
pub extern "C" fn rta_slot(va: u64) -> i32 {
    let r = rt();
    let el = r.st.pstate.el;
    let a = Access {
        write: false,
        fetch: true,
        el0: el == 0,
    };
    let Ok(t) = translate(&r.st, &r.mem, va, a) else {
        return -1;
    };
    match r.by_pa.get(&(t.pa, el)) {
        Some(&(slot, orig)) => {
            let delta = va.wrapping_sub(orig);
            let table = r.base.wrapping_add(r.calls[(el == 0) as usize] as usize) as *mut u64;
            let k = (va as usize >> 2) & (CALLS - 1);
            // SAFETY: the table and the context block are in the linear memory
            unsafe {
                *table.add(4 * k) = va;
                *table.add(4 * k + 1) = (r.tbase + slot) as u64 + 1;
                *table.add(4 * k + 2) = delta;
                *r.ctx64(ctx::DELTA) = delta;
            }
            slot as i32
        }
        None => -1,
    }
}

/// A load exclusive of `flags & 0xff` bytes (bit 8: a pair, the second register's half to the scratch word): sets
/// the exclusive monitor. Returns the first register's value.
#[unsafe(no_mangle)]
pub extern "C" fn rta_ldx(addr: u64, flags: u32) -> u64 {
    let r = rt();
    let size = flags & 0xff;
    let pair = flags & 0x100 != 0;
    if addr & (size as u64 - 1) != 0 {
        r.fault(Fault {
            kind: FaultKind::Alignment,
            va: addr,
            write: false,
            fetch: false,
        });
        return 0;
    }
    let mut b = [0u8; 16];
    if !r.access(addr, &mut b[..size as usize], false, Priv::Current) {
        return 0;
    }
    let value = u128::from_le_bytes(b);
    r.st.exclusive = Some(crate::arch::Exclusive { addr, size, value });
    if pair {
        let half = size * 8 / 2;
        let m = (1u128 << half) - 1;
        unsafe { *r.ctx64(ctx::SCRATCH) = ((value >> half) & m) as u64 };
        (value & m) as u64
    } else {
        value as u64
    }
}

/// A store exclusive (as [`rta_ldx`]'s flags): 0 if it was done, 1 if not.
#[unsafe(no_mangle)]
pub extern "C" fn rta_stx(addr: u64, flags: u32, lo: u64, hi: u64) -> u32 {
    let r = rt();
    let size = flags & 0xff;
    let pair = flags & 0x100 != 0;
    if addr & (size as u64 - 1) != 0 {
        r.fault(Fault {
            kind: FaultKind::Alignment,
            va: addr,
            write: true,
            fetch: false,
        });
        return 1;
    }
    let new = if pair {
        let half = size * 8 / 2;
        let m = (1u128 << half) - 1;
        (lo as u128 & m) | ((hi as u128 & m) << half)
    } else {
        lo as u128
    };
    let Some(mon) =
        r.st.exclusive
            .take()
            .filter(|m| m.addr == addr && m.size == size)
    else {
        return 1;
    };
    let machine = r.machine;
    let (res, code) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        m.compare_exchange(st, addr, size, mon.value, new, Priv::Current)
    });
    match res {
        Ok(true) => {
            if code && unsafe { *r.ctx32(ctx::EXC) } == 0 {
                unsafe { *r.ctx32(ctx::EXC) = 2 };
            }
            0
        }
        Ok(false) => 1,
        Err(f) => {
            r.fault(f);
            1
        }
    }
}

/// CLREX.
#[unsafe(no_mangle)]
pub extern "C" fn rta_clrex() {
    rt().st.exclusive = None;
}

/// DC ZVA: the 64-byte block of `v` is zeroed (at EL1: translated code at EL0 leaves DC ZVA to the reference).
#[unsafe(no_mangle)]
pub extern "C" fn rta_dczva(v: u64) {
    let r = rt();
    // (at EL0 with SCTLR_EL1.DZE only)
    if r.st.pstate.el == 0 && r.st.sys.sctlr_el1 & (1 << 14) == 0 {
        r.raise(Exception::undefined());
        return;
    }
    let at = v & !(crate::sys::ZVA_BYTES - 1);
    let mut zeros = [0u8; crate::sys::ZVA_BYTES as usize];
    if !r.access(at, &mut zeros, true, Priv::Current)
        && let Some(e) = r.pending.as_mut()
    {
        // (FAR is the address the instruction named)
        e.far = Some(v);
    }
}

/// MRS: the system register the instruction `insn` reads, as the reference reads it (from the runtime's state,
/// whose system registers are current while translated code runs; the general registers it does not read).
#[unsafe(no_mangle)]
pub extern "C" fn rta_mrs(insn: u32) -> u64 {
    let r = rt();
    let machine = r.machine;
    let mut fx = Vec::new();
    let (res, _) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        crate::sys::exec(st, m, insn, &mut fx)
    });
    match res {
        crate::sys::Sys::Next => {}
        crate::sys::Sys::Raise { exc, next: false } => {
            r.raise(exc);
            return 0;
        }
        _ => {
            r.raise(Exception::undefined());
            return 0;
        }
    }
    // (reading the interrupt controller's acknowledge register changes what may be taken next)
    if !fx.is_empty() {
        unsafe { *r.ctx32(ctx::ATTN) |= ATTN_CHECK };
    }
    let t = insn as usize & 31;
    if t == 31 { 0 } else { r.st.x[t] }
}

/// MSR at EL1 (the instruction `insn`, of a register `probe::sys_op` lets translated code write), the value `v`: the
/// reference writes it; the words of the context block that copy registers translated code reads follow.
#[unsafe(no_mangle)]
pub extern "C" fn rta_msr(insn: u32, v: u64) {
    let r = rt();
    let t = insn as usize & 31;
    if t != 31 {
        r.st.x[t] = v;
    }
    let machine = r.machine;
    let mut fx = Vec::new();
    let (res, _) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        crate::sys::exec(st, m, insn, &mut fx)
    });
    match res {
        crate::sys::Sys::Next => {}
        crate::sys::Sys::Raise { exc, next: false } => return r.raise(exc),
        _ => return r.raise(Exception::undefined()),
    }
    unsafe {
        *r.ctx64(ctx::SP_EL0) = r.st.sp_el0;
        *r.ctx64(ctx::TPIDR_EL0) = r.st.sys.tpidr_el0;
        *r.ctx64(ctx::TPIDRRO_EL0) = r.st.sys.tpidrro_el0;
        *r.ctx64(ctx::TPIDR_EL1) = r.st.sys.tpidr_el1;
    }
    if fx.contains(&crate::step::SysEffect::InterruptWindow) {
        unsafe { *r.ctx32(ctx::ATTN) |= ATTN_CHECK };
    }
}

/// A write to DAIF at EL1: `op` 0 sets the mask bits `v`, 1 clears them, 2 writes `v`. An interrupt now unmasked
/// and pending makes translated code leave after the instruction (the dispatcher takes it).
#[unsafe(no_mangle)]
pub extern "C" fn rta_daif(op: u32, v: u64) {
    let r = rt();
    let old = r.st.pstate.daif;
    let new = match op {
        0 => old | v as u32 & 0x3c0,
        1 => old & !(v as u32),
        _ => v as u32 & 0x3c0,
    };
    r.st.pstate.daif = new;
    unsafe { *r.ctx64(ctx::DAIF) = new as u64 };
    if old & !new != 0 {
        let p = r.machine();
        if p.irq_pending() || p.fiq_pending() {
            unsafe { *r.ctx32(ctx::ATTN) |= ATTN_CHECK };
        }
    }
}

/// A floating-point or SIMD instruction `insn` at `pc`, by the reference: the general registers, the stack pointer
/// and the flags are taken from the context block and written back (the vector registers and FPCR/FPSR live in
/// the runtime's state).
#[unsafe(no_mangle)]
pub extern "C" fn rta_fp(insn: u32, pc: u64) {
    let r = rt();
    unsafe {
        for k in 0..31 {
            r.st.x[k] = *r.ctx64(ctx::X + 8 * k as u64);
        }
        let sp = *r.ctx64(ctx::SP);
        r.st.set_sp(sp);
        r.st.pstate.nzcv = materialize(
            *r.ctx32(ctx::FK),
            *r.ctx64(ctx::FA),
            *r.ctx64(ctx::FB),
            *r.ctx64(ctx::FR),
        );
    }
    r.st.pc = pc;
    let machine = r.machine;
    let (res, code) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        crate::fp::exec(st, m, insn)
    });
    match res {
        crate::sys::Sys::Next => {}
        crate::sys::Sys::Raise { exc, next: false } => {
            r.raise(exc);
            return;
        }
        _ => {
            r.raise(Exception::undefined());
            return;
        }
    }
    if code && unsafe { *r.ctx32(ctx::EXC) } == 0 {
        unsafe { *r.ctx32(ctx::EXC) = 2 };
    }
    unsafe {
        for k in 0..31 {
            *r.ctx64(ctx::X + 8 * k as u64) = r.st.x[k];
        }
        *r.ctx64(ctx::SP) = r.st.sp();
        *r.ctx32(ctx::FK) = fk::NZCV;
        *r.ctx64(ctx::FR) = r.st.pstate.nzcv as u64;
    }
}

/// The high 64 bits of the 128-bit product (`signed`: of the operands as signed numbers).
#[unsafe(no_mangle)]
pub extern "C" fn rta_mulh(a: u64, b: u64, signed: u32) -> u64 {
    if signed != 0 {
        ((a as i64 as i128 * b as i64 as i128) >> 64) as u64
    } else {
        ((a as u128 * b as u128) >> 64) as u64
    }
}
