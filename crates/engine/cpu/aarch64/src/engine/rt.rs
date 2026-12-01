//! What AArch64's translated code shares with the engine: its words in the context block, the record of the last
//! flag-setting operation, and the runtime functions translated code calls for what it does not do inline (memory
//! accesses that need the page tables or a device, the exclusive monitor, the flags of a record, the unit of an
//! indirect call).
//!
//! The functions are exported from the browser module as `rta_*` (x86's are `rt_*`: both instruction sets' engines
//! are linked into each module).

use std::cell::{Cell, RefCell};

use crate::arch::{ArchState, nzcv};
use crate::exc::{Exception, Fault, FaultKind};
use crate::mem::{Memory, Priv};
use crate::platform::Platform;
use crate::tlb::{Tlb, TlbMem};

pub use tm_engine::layout::{
    ATTN_CHECK, ATTN_STOP, BLOCK_BYTES, CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF,
    MAX_SLOTS, TLB_BYTES, TLB_OFF, why,
};

/// Offsets in the context block (one per vCPU, in linear memory): AArch64's own words after the shared ones.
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
    /// CPACR_EL1.FPEN (its bits 21..20, a u32), which translated code looks at before a floating-point or SIMD
    /// instruction it computes itself; FPCR and FPSR (u32 each), which it reads and adds flags to
    pub const FPEN: u64 = DAIF + 8;
    pub const FPCR: u64 = FPEN + 4;
    pub const FPSR: u64 = FPEN + 8;
    /// V12..V31 (16 bytes each); V0..V11 are at `V_LOW`, in the bytes before the shared words
    pub const V_HIGH: u64 = FPEN + 16;
    pub const V_LOW: u64 = 0;
    /// The exclusive monitor while translated code runs (`tm_engine::emit::Monitor`): address, value (low and high
    /// halves), size in bytes (u32, 0: none); the state's `exclusive` is copied in and out with the registers
    pub const MON_ADDR: u64 = V_HIGH + 20 * 16;
    pub const MON_VALUE: u64 = MON_ADDR + 8;
    pub const MON_HIGH: u64 = MON_ADDR + 16;
    pub const MON_SIZE: u64 = MON_ADDR + 24;
    pub const MON: tm_engine::emit::Monitor = tm_engine::emit::Monitor {
        addr: MON_ADDR,
        value: MON_VALUE,
        high: MON_HIGH,
        size: MON_SIZE,
    };
    pub const END: u64 = MON_SIZE + 8;
    /// Where SIMD and floating-point register `r` is while translated code runs (the reference's are the state's,
    /// copied in and out around it)
    pub const fn v(r: u32) -> u64 {
        if r < 12 {
            V_LOW + 16 * r as u64
        } else {
            V_HIGH + 16 * (r as u64 - 12)
        }
    }
}
const _: () = assert!(ctx::END <= TLB_OFF);
const _: () = assert!(ctx::V_LOW + 12 * 16 <= ctx::EXC);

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
    /// what every instruction set's runtime keeps
    pub core: tm_engine::rt::Core<super::Arm>,
    /// The architectural state. While translated code runs, only what it cannot change is current here (the
    /// system registers, the exception level, the exclusive monitor): what the memory accesses need.
    pub st: ArchState,

    pub machine: *mut dyn Platform,

    /// the exception an instruction raised (the context's EXC word is 1)
    pub pending: Option<Exception>,

    /// the translations the reference and the slow paths remember
    pub ref_tlb: Tlb,
    /// what the system semantics said while the reference ran (kept, not made again for every run)
    pub fx: Vec<crate::step::SysEffect>,
}

impl std::ops::Deref for Runtime {
    type Target = tm_engine::rt::Core<super::Arm>;
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl std::ops::DerefMut for Runtime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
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
    /// What the reference's walks remember goes (the dispatcher forgets the remembered translations of translated
    /// code).
    /// The SIMD and floating-point registers into the context block (translated code is about to run), and back.
    pub fn v_to_ctx(&mut self) {
        for r in 0..32u32 {
            let v = self.st.v[r as usize];
            // SAFETY: the context block's words, in the linear memory, 8-byte aligned
            unsafe {
                *self.ctx64(ctx::v(r)) = v as u64;
                *self.ctx64(ctx::v(r) + 8) = (v >> 64) as u64;
            }
        }
    }
    pub fn v_from_ctx(&mut self) {
        for r in 0..32u32 {
            // SAFETY: as in `v_to_ctx`
            let (lo, hi) = unsafe { (*self.ctx64(ctx::v(r)), *self.ctx64(ctx::v(r) + 8)) };
            self.st.v[r as usize] = lo as u128 | (hi as u128) << 64;
        }
    }
    /// The SIMD registers instruction `i` may read or write (its Rd or Rt and the three after it, for the structures;
    /// Rn; Rm, and Rm's low four bits, for the forms by element; Ra or Rt2), from the context block, and back.
    pub fn v_named_from_ctx(&mut self, i: u32) {
        for r in fp_regs(i) {
            // SAFETY: as in `v_to_ctx`
            let (lo, hi) = unsafe { (*self.ctx64(ctx::v(r)), *self.ctx64(ctx::v(r) + 8)) };
            self.st.v[r as usize] = lo as u128 | (hi as u128) << 64;
        }
    }
    pub fn v_named_to_ctx(&mut self, i: u32) {
        for r in fp_regs(i) {
            let v = self.st.v[r as usize];
            // SAFETY: as in `v_to_ctx`
            unsafe {
                *self.ctx64(ctx::v(r)) = v as u64;
                *self.ctx64(ctx::v(r) + 8) = (v >> 64) as u64;
            }
        }
    }
    /// CPACR_EL1.FPEN, FPCR and FPSR into the context block.
    pub fn fpen_to_ctx(&mut self) {
        // SAFETY: as in `v_to_ctx`
        unsafe {
            *self.ctx32(ctx::FPEN) = (self.st.sys.cpacr_el1 >> 20 & 3) as u32;
            *self.ctx32(ctx::FPCR) = self.st.fpcr;
            *self.ctx32(ctx::FPSR) = self.st.fpsr;
        }
    }
    /// FPSR from the context block (translated code adds flags to it there).
    pub fn fpsr_from_ctx(&mut self) {
        // SAFETY: as in `v_to_ctx`
        self.st.fpsr = unsafe { *self.ctx32(ctx::FPSR) };
    }
    pub fn forget_walks(&mut self) {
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
            let world = &self.core.world;
            let note = |pa: u64, len: u64| {
                if world.is_code(pa & !0xfff) {
                    code.borrow_mut().push((pa, len));
                }
            };
            let mut m = TlbMem {
                mem: &self.core.mem,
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

    /// The exclusive monitor into the context block (translated code is about to run, or a runtime function changed
    /// it), and back.
    pub fn monitor_to_ctx(&mut self) {
        let m = self.st.exclusive;
        // SAFETY: the context block's words, in the linear memory
        unsafe {
            *self.ctx32(ctx::MON_SIZE) = m.map_or(0, |m| m.size);
            if let Some(m) = m {
                *self.ctx64(ctx::MON_ADDR) = m.addr;
                *self.ctx64(ctx::MON_VALUE) = m.value as u64;
                *self.ctx64(ctx::MON_HIGH) = (m.value >> 64) as u64;
            }
        }
    }
    pub fn monitor_from_ctx(&mut self) {
        // SAFETY: as in `monitor_to_ctx`
        self.st.exclusive = unsafe {
            let size = *self.ctx32(ctx::MON_SIZE);
            (size != 0).then(|| crate::arch::Exclusive {
                addr: *self.ctx64(ctx::MON_ADDR),
                size,
                value: *self.ctx64(ctx::MON_VALUE) as u128
                    | (*self.ctx64(ctx::MON_HIGH) as u128) << 64,
            })
        };
    }

    /// A load or store by translated code that did not find its page in the inline tables (`tm_engine::rt::access`).
    fn access(&mut self, va: u64, buf: &mut [u8], write: bool, p: Priv) -> bool {
        tm_engine::rt::access(self, va, buf, write, p)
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_load"))]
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_store"))]
pub extern "C" fn rta_store(addr: u64, flags: u32, value: u64) {
    let r = rt();
    let size = (flags & 0xff) as usize;
    let mut b = value.to_le_bytes();
    r.access(addr, &mut b[..size], true, priv_of(flags));
}

/// The registers `Runtime::v_named_from_ctx` copies. (Copying all 32 each way took most of the time of a call:
/// 70% of `rt_fp`'s.)
fn fp_regs(i: u32) -> [u32; 8] {
    let rd = i & 31;
    [
        rd,
        (rd + 1) % 32,
        (rd + 2) % 32,
        (rd + 3) % 32,
        i >> 5 & 31,
        i >> 16 & 31,
        i >> 16 & 15,
        i >> 10 & 31,
    ]
}

/// Load 16 bytes (`flags`: as `rta_load`'s) into the context block's scratch area.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_load128"))]
pub extern "C" fn rta_load128(addr: u64, flags: u32) {
    let r = rt();
    let mut b = [0u8; 16];
    if !r.access(addr, &mut b, false, priv_of(flags)) {
        return;
    }
    // SAFETY: the scratch area is 32 bytes of the context block
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), r.ctx64(ctx::SCRATCH) as *mut u8, 16) };
}

/// Store the 16 bytes in the context block's scratch area (`flags`: as `rta_store`'s).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_store128"))]
pub extern "C" fn rta_store128(addr: u64, flags: u32) {
    let r = rt();
    let mut b = [0u8; 16];
    // SAFETY: as in `rta_load128`
    unsafe {
        std::ptr::copy_nonoverlapping(r.ctx64(ctx::SCRATCH) as *const u8, b.as_mut_ptr(), 16)
    };
    r.access(addr, &mut b, true, priv_of(flags));
}

/// The NZCV of a flags record.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_flags"))]
pub extern "C" fn rta_flags(kind: u32, a: u64, b: u64, r: u64) -> u64 {
    materialize(kind, a, b, r) as u64
}

/// The slot of the unit of the function at `va` (the target of an indirect call), whose code is now at its
/// original place plus the delta it writes to the context; or -1 if there is none now.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_slot"))]
pub extern "C" fn rta_slot(va: u64) -> i32 {
    let r = rt();
    let el = r.st.pstate.el;
    // (through the translations the reference remembers: a walk for every indirect call that misses the table of
    // recent calls took a tenth of a boot's busy time in this function's walks)
    let Ok(pa) = r.ref_tlb.fetch_pa(&r.st, &r.core.mem, va) else {
        return -1;
    };
    r.slot_at(va, pa, el, el == 0)
}

/// A load exclusive of `flags & 0xff` bytes (bit 8: a pair, the second register's half to the scratch word): sets
/// the exclusive monitor. Returns the first register's value.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_ldx"))]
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
    r.monitor_to_ctx();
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_stx"))]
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
    // (the monitor is the context block's while translated code runs; taken: closed, whatever comes of it)
    r.monitor_from_ctx();
    let mon = r.st.exclusive.take();
    r.monitor_to_ctx();
    let Some(mon) = mon.filter(|m| m.addr == addr && m.size == size) else {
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_clrex"))]
pub extern "C" fn rta_clrex() {
    let r = rt();
    r.st.exclusive = None;
    r.monitor_to_ctx();
}

/// DC ZVA: the 64-byte block of `v` is zeroed (at EL1: translated code at EL0 leaves DC ZVA to the reference).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_dczva"))]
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_mrs"))]
pub extern "C" fn rta_mrs(insn: u32) -> u64 {
    let r = rt();
    r.fpsr_from_ctx();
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
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_msr"))]
pub extern "C" fn rta_msr(insn: u32, v: u64) {
    let r = rt();
    r.fpsr_from_ctx();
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
    // (FPEN, FPCR and FPSR as the write left them)
    r.fpen_to_ctx();
    if fx.contains(&crate::step::SysEffect::InterruptWindow) {
        unsafe { *r.ctx32(ctx::ATTN) |= ATTN_CHECK };
    }
}

/// A write to DAIF at EL1: `op` 0 sets the mask bits `v`, 1 clears them, 2 writes `v`. An interrupt now unmasked
/// and pending makes translated code leave after the instruction (the dispatcher takes it).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_daif"))]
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

/// A floating-point or SIMD instruction `insn` at `pc`, by the reference: the general registers, the stack pointer,
/// the flags and the SIMD registers it names are taken from the context block and written back (FPCR and FPSR live
/// in the runtime's state).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_fp"))]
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
    r.v_named_from_ctx(insn);
    r.fpsr_from_ctx();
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
    r.v_named_to_ctx(insn);
    // SAFETY: the context block's word
    unsafe { *r.ctx32(ctx::FPSR) = r.st.fpsr };
}

/// The runtime functions translated code imports.
pub fn runtime() -> Vec<tm_engine::host::RtFn> {
    let addrs: [*const (); 14] = [
        rta_load as *const (),
        rta_store as *const (),
        rta_flags as *const (),
        rta_slot as *const (),
        rta_ldx as *const (),
        rta_stx as *const (),
        rta_clrex as *const (),
        rta_dczva as *const (),
        rta_mrs as *const (),
        rta_daif as *const (),
        rta_fp as *const (),
        rta_msr as *const (),
        rta_load128 as *const (),
        rta_store128 as *const (),
    ];
    super::lower::RT_IMPORTS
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

impl tm_engine::rt::Misses for Runtime {
    type Arch = super::Arm;
    type How = Priv;
    type Fault = Fault;
    fn core(&mut self) -> &mut tm_engine::rt::Core<super::Arm> {
        &mut self.core
    }
    fn reference_access(
        &mut self,
        va: u64,
        buf: &mut [u8],
        write: bool,
        p: Priv,
    ) -> (Result<(), Fault>, bool) {
        let machine = self.machine;
        self.with_memory(unsafe { &mut *machine }, |m, st| {
            if write {
                m.write(st, va, buf, p)
            } else {
                m.read(st, va, buf, p)
            }
        })
    }
    fn fault(&mut self, f: Fault) {
        Runtime::fault(self, f);
    }
    fn page_of(&mut self, va: u64, write: bool, p: Priv) -> Option<tm_engine::rt::Page> {
        let machine = self.machine;
        // (Armv8.0 without the hardware update of the access and dirty flags: a write's translation of a page it may
        // not write faults, and sets nothing)
        let (h, _) = self.with_memory(unsafe { &mut *machine }, |m, st| {
            m.page(st, crate::mmu::untag(st, va), write, p)
        });
        h.ok().map(|h| tm_engine::rt::Page {
            pa: h.pa,
            // (a device's memory is not remembered)
            ram: if h.device { None } else { h.ram },
            size: h.size,
            global: h.global,
        })
    }
    fn user(&self, p: Priv) -> bool {
        self.st.pstate.el == 0 || p == Priv::Unprivileged
    }
}
