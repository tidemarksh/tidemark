//! What RISC-V's translated code shares with the engine: its words in the context block, and the runtime functions
//! translated code calls for what it does not do inline (memory accesses that need the page tables or a device, LR,
//! SC and the AMOs, the CSRs, the instructions it leaves to the reference, the unit of an indirect call).
//!
//! The functions are exported from the browser module as `rt_*` (named `rtr_*` here: every instruction set's engine
//! is linked into the native tools).

use std::cell::{Cell, RefCell};

use crate::arch::{ArchState, level, sstatus};
use crate::exc::{Exception, Fault};
use crate::mem::Memory;
use crate::platform::{CallOutcome, Platform};
use crate::step::SysEffect;
use crate::tlb::{Tlb, TlbMem};

pub use tm_engine::layout::{
    ATTN_CHECK, ATTN_STOP, BLOCK_BYTES, CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF,
    MAX_SLOTS, TLB_BYTES, TLB_OFF, why,
};

/// Offsets in the context block (one per vCPU, in linear memory): RISC-V's own words after the shared ones.
pub mod ctx {
    pub use tm_engine::layout::ctx::*;
    /// x0..x31 (x0's word is always 0)
    pub const X: u64 = OWN;
    pub const PC: u64 = X + 32 * 8;
    /// f0..f31
    pub const F: u64 = PC + 8;
    /// `fcsr` (u32), which translated code reads and adds flags to; `sstatus.FS` (u32: 0 off), which it looks at
    /// before a floating-point instruction it computes itself
    pub const FCSR: u64 = F + 32 * 8;
    pub const FS: u64 = FCSR + 4;
    /// `sstatus.VS` (u32: 0 off), which translated code looks at before a vector instruction it computes itself;
    /// then `vl`, `vtype`, `vstart` (u64 each) and v0..v31 (16 bytes each, 16-byte aligned), copied in and out while
    /// the vector unit is on (else they are the state's alone, and `vtype` here is `VTYPE_OFF`, which no translated
    /// instruction expects)
    pub const VS: u64 = FS + 4;
    pub const VL: u64 = VS + 4;
    pub const VTYPE: u64 = VL + 8;
    pub const VSTART: u64 = VTYPE + 8;
    pub const V: u64 = (VSTART + 8 + 15) & !15;
    /// The reservation of the last LR while translated code runs (`tm_engine::emit::Monitor`): address, value, (a
    /// pair's high half: none here), size in bytes (u32, 0: none); the state's `reservation` is copied in and out with
    /// the registers
    pub const MON_ADDR: u64 = V + 32 * 16;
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
    pub const VTYPE_OFF: u64 = u64::MAX;
}
const _: () = assert!(ctx::END <= TLB_OFF);

/// What the runtime functions work on while translated code runs. One per vCPU; the engine points [`CURRENT`] at
/// it around a call into translated code.
pub struct Runtime {
    /// what every instruction set's runtime keeps
    pub core: tm_engine::rt::Core<super::Rv>,
    /// The architectural state. While translated code runs, only what it cannot change is current here (the CSRs,
    /// the level, the reservation): what the memory accesses need.
    pub st: ArchState,

    pub machine: *mut dyn Platform,

    /// the exception an instruction raised (the context's EXC word is 1)
    pub pending: Option<Exception>,

    /// the translations the reference and the slow paths remember
    pub ref_tlb: Tlb,
    /// what the system semantics said while the reference ran (kept, not made again for every run)
    pub fx: Vec<SysEffect>,
    /// the pages of the user half S-mode reached while `sstatus.SUM` was set, remembered in the kernel's inline table:
    /// they go when SUM is cleared (Linux sets it around every access to user memory, which must not forget the rest)
    pub sum_pages: Vec<u64>,
    /// `sstatus.SUM` and `MXR` as the inline tables were filled under
    pub access: u64,
}

impl std::ops::Deref for Runtime {
    type Target = tm_engine::rt::Core<super::Rv>;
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
    fn csr_read(&mut self, _: u16) -> Option<u64> {
        None
    }
    fn csr_write(&mut self, _: u16, _: u64) -> Option<()> {
        None
    }
    fn sbi(&mut self, _: &mut [u64; 8]) -> CallOutcome {
        CallOutcome::Done
    }
    fn interrupts(&mut self) -> u64 {
        0
    }
}

impl Runtime {
    pub fn raise(&mut self, e: Exception) {
        self.pending = Some(e);
        unsafe { *self.ctx32(ctx::EXC) = 1 };
    }
    fn fault(&mut self, f: Fault) {
        self.raise(Exception::from_fault(f));
    }
    pub fn machine(&mut self) -> &mut dyn Platform {
        // SAFETY: set by the engine for the duration of the run
        unsafe { &mut *self.machine }
    }
    pub fn forget_walks(&mut self) {
        self.ref_tlb.flush();
    }

    /// The floating-point registers into the context block (translated code is about to run), and back.
    pub fn f_to_ctx(&mut self) {
        // SAFETY: the context block's words, in the linear memory, 8-byte aligned
        unsafe {
            for r in 0..32 {
                *self.ctx64(ctx::F + 8 * r as u64) = self.st.f[r];
            }
            *self.ctx32(ctx::FCSR) = self.st.fcsr;
            *self.ctx32(ctx::FS) = (self.st.fs() != sstatus::OFF) as u32;
        }
    }
    pub fn f_from_ctx(&mut self) {
        // (translated code that wrote a floating-point register or a flag made the unit dirty, as the reference
        // does)
        let mut changed = false;
        // SAFETY: as in `f_to_ctx`
        unsafe {
            for r in 0..32 {
                let v = *self.ctx64(ctx::F + 8 * r as u64);
                changed |= v != self.st.f[r];
                self.st.f[r] = v;
            }
            let fcsr = *self.ctx32(ctx::FCSR);
            changed |= fcsr != self.st.fcsr;
            self.st.fcsr = fcsr;
        }
        if changed {
            self.st.fs_dirty();
        }
    }
    /// The vector unit's state into the context block (translated code is about to run, or the reference ran a vector
    /// instruction for it), and back: while the unit is on (off, translated code leaves its instructions to the
    /// reference, which raises).
    pub fn v_to_ctx(&mut self) {
        let on = self.st.vs() != sstatus::OFF;
        // SAFETY: as in `f_to_ctx` (the registers' words are 16-byte aligned in the block, which itself is only known to
        // be 8-byte aligned: unaligned accesses)
        unsafe {
            *self.ctx32(ctx::VS) = on as u32;
            if !on {
                *self.ctx64(ctx::VTYPE) = ctx::VTYPE_OFF;
            } else {
                *self.ctx64(ctx::VL) = self.st.vl;
                *self.ctx64(ctx::VTYPE) = self.st.vtype;
                *self.ctx64(ctx::VSTART) = self.st.vstart;
                for r in 0..32 {
                    (self.ctx64(ctx::V + 16 * r as u64) as *mut u128).write_unaligned(self.st.v[r]);
                }
            }
        }
    }
    pub fn v_from_ctx(&mut self) {
        // SAFETY: as in `v_to_ctx`
        unsafe {
            if *self.ctx32(ctx::VS) == 0 {
                return;
            }
            let mut changed = false;
            for r in 0..32 {
                let v = (self.ctx64(ctx::V + 16 * r as u64) as *const u128).read_unaligned();
                changed |= v != self.st.v[r];
                self.st.v[r] = v;
            }
            let (vl, vtype, vstart) = (
                *self.ctx64(ctx::VL),
                *self.ctx64(ctx::VTYPE),
                *self.ctx64(ctx::VSTART),
            );
            changed |= (vl, vtype, vstart) != (self.st.vl, self.st.vtype, self.st.vstart);
            (self.st.vl, self.st.vtype, self.st.vstart) = (vl, vtype, vstart);
            if changed {
                self.st.vs_dirty();
            }
        }
    }
    /// The integer registers from the context block (an instruction the reference runs for translated code), and
    /// back.
    fn x_from_ctx(&mut self) {
        for r in 1..32 {
            // SAFETY: as in `f_to_ctx`
            self.st.x[r] = unsafe { *self.ctx64(ctx::X + 8 * r as u64) };
        }
    }
    fn x_to_ctx(&mut self) {
        for r in 1..32 {
            // SAFETY: as in `f_to_ctx`
            unsafe { *self.ctx64(ctx::X + 8 * r as u64) = self.st.x[r] };
        }
    }

    /// Run `f` on the guest memory as the reference sees it (the machine for the devices); the writes it makes
    /// to pages with translated code are noted afterwards. Returns what `f` returned and whether code was written.
    pub fn with_memory<R>(
        &mut self,
        machine: &mut dyn Platform,
        f: impl FnOnce(&mut TlbMem, &mut ArchState) -> R,
    ) -> (R, bool) {
        let code: RefCell<Vec<(u64, u64)>> = RefCell::new(Vec::new());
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

    /// Whether an interrupt is pending, enabled in `sie` and allowed (at U-mode any; at S-mode with `sstatus.SIE`).
    fn deliverable(&mut self) -> bool {
        let allowed = self.st.level == level::U || self.st.csr.sstatus & sstatus::SIE != 0;
        let machine = self.machine;
        // SAFETY: the machine is the run's while translated code runs
        allowed && crate::sys::pending_on(&mut self.st, unsafe { &mut *machine }) != 0
    }

    /// `sstatus`'s SUM or MXR changed: what the inline tables remember under the old values that the new ones do not
    /// allow goes (MXR: everything; SUM cleared: the user pages S-mode reached through it).
    pub fn access_changed(&mut self) {
        let now = self.st.csr.sstatus & (sstatus::SUM | sstatus::MXR);
        let was = std::mem::replace(&mut self.access, now);
        if (was ^ now) & sstatus::MXR != 0 {
            self.sum_pages.clear();
            self.core.tlb_flush();
            return;
        }
        if was & !now & sstatus::SUM != 0 {
            for va in std::mem::take(&mut self.sum_pages) {
                self.core.tlb_flush_page(va);
            }
        }
    }

    /// After an access of `size` bytes at `va` that succeeded: its page remembered for translated code
    /// (`tm_engine::rt::remember`).
    fn remember(&mut self, va: u64, size: u32, write: bool) {
        tm_engine::rt::remember(self, va, size, write, ());
    }

    /// The reservation into the context block (translated code is about to run, or a runtime function changed it),
    /// and back.
    pub fn monitor_to_ctx(&mut self) {
        let m = self.st.reservation;
        // SAFETY: the context block's words, in the linear memory
        unsafe {
            *self.ctx32(ctx::MON_SIZE) = m.map_or(0, |m| m.size);
            if let Some(m) = m {
                *self.ctx64(ctx::MON_ADDR) = m.addr;
                *self.ctx64(ctx::MON_VALUE) = m.value;
            }
        }
    }
    pub fn monitor_from_ctx(&mut self) {
        // SAFETY: as in `monitor_to_ctx`
        self.st.reservation = unsafe {
            let size = *self.ctx32(ctx::MON_SIZE);
            (size != 0).then(|| crate::arch::Reservation {
                addr: *self.ctx64(ctx::MON_ADDR),
                size,
                value: *self.ctx64(ctx::MON_VALUE),
            })
        };
    }

    /// A load or store by translated code that did not find its page in the inline tables (`tm_engine::rt::access`).
    fn access(&mut self, va: u64, buf: &mut [u8], write: bool) -> bool {
        tm_engine::rt::access(self, va, buf, write, ())
    }

    /// The instruction `insn` (32-bit, a compressed one given expanded; `len` bytes) at `pc`, by the reference, on
    /// the registers in the context block: what it wrote goes back there. Its effects on the translations and the
    /// interrupts are applied here: those that need the dispatcher make translated code leave after it.
    fn reference(&mut self, insn: u32, len: u32, pc: u64, fp: bool) {
        self.x_from_ctx();
        if fp {
            self.f_from_ctx();
        }
        // (a vector instruction, or a CSR instruction that may read or write the vector unit's CSRs)
        self.v_from_ctx();
        self.st.pc = pc;
        // (a vector load or store: its base address, whose page is remembered for translated code after it, as a
        // scalar access that missed the inline table is; else every later vector access to the page misses again)
        let vector_access = (crate::vec::is_vector(insn) && matches!(insn & 0x7f, 0x07 | 0x27))
            .then(|| (self.st.x[(insn >> 15 & 31) as usize], insn & 0x7f == 0x27));
        let machine = self.machine;
        let mut fx = std::mem::take(&mut self.fx);
        let (res, code) = self.with_memory(unsafe { &mut *machine }, |m, st| {
            if crate::fp::is_fp(insn) {
                crate::fp::exec(st, m, insn)
            } else if crate::vec::is_vector(insn) {
                crate::vec::exec(st, m, insn)
            } else {
                crate::sys::exec(st, m, insn, &mut fx)
            }
        });
        let _ = len;
        match res {
            crate::sys::Sys::Next => {}
            crate::sys::Sys::Raise(e) => {
                fx.clear();
                self.fx = fx;
                return self.raise(e);
            }
            _ => {
                fx.clear();
                self.fx = fx;
                return self.raise(Exception::illegal(insn));
            }
        }
        if code && unsafe { *self.ctx32(ctx::EXC) } == 0 {
            unsafe { *self.ctx32(ctx::EXC) = 2 };
        }
        if let Some((base, write)) = vector_access {
            self.remember(base, 1, write);
        }
        self.x_to_ctx();
        if fp {
            self.f_to_ctx();
        }
        self.v_to_ctx();
        for e in fx.drain(..) {
            match e {
                SysEffect::AccessChanged => self.access_changed(),
                // (an interrupt the instruction let through: translated code leaves after it, and the dispatcher
                // takes it; as AArch64's DAIF, only if one is pending, enabled and allowed now)
                SysEffect::InterruptWindow if self.deliverable() => unsafe {
                    *self.ctx32(ctx::ATTN) |= ATTN_CHECK
                },
                // (the floating-point unit turned on or off: the word translated code looks at follows)
                SysEffect::ModeChanged => unsafe {
                    *self.ctx32(ctx::FS) = (self.st.fs() != sstatus::OFF) as u32;
                },
                _ => {}
            }
        }
        self.fx = fx;
    }
}

/// Load `size` bytes, zero-extended.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_load"))]
pub extern "C" fn rtr_load(addr: u64, size: u32) -> u64 {
    let r = rt();
    let mut b = [0u8; 8];
    if !r.access(addr, &mut b[..size as usize], false) {
        return 0;
    }
    u64::from_le_bytes(b)
}

/// Store the low `size` bytes of `value`.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_store"))]
pub extern "C" fn rtr_store(addr: u64, size: u32, value: u64) {
    let r = rt();
    let mut b = value.to_le_bytes();
    r.access(addr, &mut b[..size as usize], true);
}

/// The slot of the unit of the function at `va` (the target of an indirect call), whose code is now at its
/// original place plus the delta it writes to the context; or -1 if there is none now.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_slot"))]
pub extern "C" fn rtr_slot(va: u64) -> i32 {
    let r = rt();
    let l = r.st.level;
    let Ok(pa) = r.ref_tlb.fetch_pa(&r.st, &r.core.mem, va) else {
        return -1;
    };
    r.slot_at(va, pa, l, l == level::U)
}

/// The atomic instructions (LR, SC, the AMOs, AMOCAS of up to 8 bytes) by the reference's meaning: `insn` is the
/// instruction, `a` its rs1's value (the address), `b` its rs2's, `c` its rd's (AMOCAS's expected value). Returns what
/// it writes to rd.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_atomic"))]
pub extern "C" fn rtr_atomic(insn: u32, a: u64, b: u64, c: u64) -> u64 {
    let r = rt();
    let (rd, rs1, rs2) = ((insn >> 7) & 31, (insn >> 15) & 31, (insn >> 20) & 31);
    // (on a state of its own registers: the instruction reads only these three)
    let saved = (
        r.st.x[rs1 as usize],
        r.st.x[rs2 as usize],
        r.st.x[rd as usize],
    );
    r.st.x[rd as usize] = c;
    r.st.x[rs2 as usize] = b;
    r.st.x[rs1 as usize] = a;
    r.st.x[0] = 0;
    // (LR and SC: on the reservation, the context block's while translated code runs)
    r.monitor_from_ctx();
    let machine = r.machine;
    let ((exc, out), code) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        let mut e = crate::exec::Exec::new(st, m, insn);
        crate::sem::exec(&mut e, insn, 4, 0);
        (e.exc, if rd == 0 { 0 } else { e.st.x[rd as usize] })
    });
    r.monitor_to_ctx();
    r.st.x[rs1 as usize] = saved.0;
    r.st.x[rs2 as usize] = saved.1;
    r.st.x[rd as usize] = saved.2;
    r.st.x[0] = 0;
    if let Some(e) = exc {
        r.raise(e);
        return 0;
    }
    if code && unsafe { *r.ctx32(ctx::EXC) } == 0 {
        unsafe { *r.ctx32(ctx::EXC) = 2 };
    }
    out
}

/// A system, floating-point or vector instruction `insn` (of `len` bytes, given expanded) at `pc`, by the reference,
/// on the registers in the context block (`fp`: the floating-point registers too).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_ref"))]
pub extern "C" fn rtr_ref(insn: u32, len: u32, pc: u64, fp: u32) {
    rt().reference(insn, len, pc, fp != 0);
}

/// CBO.ZERO (the instruction `insn`) of the block of `v` (illegal at U-mode without `senvcfg.CBZE`).
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_zero"))]
pub extern "C" fn rtr_zero(v: u64, insn: u32) {
    let r = rt();
    if r.st.level == level::U && r.st.csr.senvcfg & (1 << 7) == 0 {
        return r.raise(Exception::illegal(insn));
    }
    let mut zeros = [0u8; 64];
    if !r.access(v & !63, &mut zeros, true)
        && let Some(e) = r.pending.as_mut()
    {
        // (stval is the address the instruction named)
        e.tval = v;
    }
}

/// The runtime functions translated code imports.
pub fn runtime() -> Vec<tm_engine::host::RtFn> {
    let addrs: [*const (); 7] = [
        rtr_load as *const (),
        rtr_store as *const (),
        rtr_slot as *const (),
        rtr_atomic as *const (),
        rtr_ref as *const (),
        rtr_zero as *const (),
        rtr_fp as *const (),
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

/// A floating-point instruction `insn` that translated code does not compute itself, by the reference, on its
/// operands' bits (`a`, `b`, `c`: rs1's, rs2's, rs3's; an integer source's in `a`): what it writes to rd (an integer
/// register or a floating-point one), with its flags added to `fcsr` in the context block.
#[cfg_attr(feature = "runtime-exports", unsafe(export_name = "rt_fp"))]
pub extern "C" fn rtr_fp(insn: u32, a: u64, b: u64, c: u64) -> u64 {
    let r = rt();
    let (rd, rs1, rs2, rs3) = (
        (insn >> 7) as usize & 31,
        (insn >> 15) as usize & 31,
        (insn >> 20) as usize & 31,
        (insn >> 27) as usize & 31,
    );
    let saved_x = (r.st.x[rs1], r.st.x[rd]);
    r.st.fcsr = unsafe { *r.ctx32(ctx::FCSR) };
    r.st.f[rs3] = c;
    r.st.f[rs2] = b;
    r.st.f[rs1] = a;
    r.st.x[rs1] = a;
    r.st.x[0] = 0;
    let machine = r.machine;
    let (res, _) = r.with_memory(unsafe { &mut *machine }, |m, st| {
        crate::fp::exec(st, m, insn)
    });
    let out = if super::lower::fp_writes_x(insn) {
        if rd == 0 { 0 } else { r.st.x[rd] }
    } else {
        r.st.f[rd]
    };
    (r.st.x[rs1], r.st.x[rd]) = saved_x;
    r.st.x[0] = 0;
    match res {
        crate::sys::Sys::Next => {}
        crate::sys::Sys::Raise(e) => {
            r.raise(e);
            return 0;
        }
        _ => {
            r.raise(Exception::illegal(insn));
            return 0;
        }
    }
    unsafe { *r.ctx32(ctx::FCSR) = r.st.fcsr };
    out
}

impl tm_engine::rt::Misses for Runtime {
    type Arch = super::Rv;
    type How = ();
    type Fault = Fault;
    fn core(&mut self) -> &mut tm_engine::rt::Core<super::Rv> {
        &mut self.core
    }
    fn reference_access(
        &mut self,
        va: u64,
        buf: &mut [u8],
        write: bool,
        _: (),
    ) -> (Result<(), Fault>, bool) {
        let machine = self.machine;
        self.with_memory(unsafe { &mut *machine }, |m, st| {
            if write {
                m.write(st, va, buf)
            } else {
                m.read(st, va, buf)
            }
        })
    }
    fn fault(&mut self, f: Fault) {
        Runtime::fault(self, f);
    }
    fn page_of(&mut self, va: u64, write: bool, _: ()) -> Option<tm_engine::rt::Page> {
        let machine = self.machine;
        // (with Svade a write's translation of a page that is not dirty faults, and sets nothing)
        let (h, _) = self.with_memory(unsafe { &mut *machine }, |m, st| m.page(st, va, write));
        h.ok().map(|h| tm_engine::rt::Page {
            pa: h.pa,
            ram: h.ram,
            size: h.size,
            global: h.global,
        })
    }
    fn user(&self, _: ()) -> bool {
        self.st.level == level::U
    }
    fn may_remember(&mut self, va: u64, user: bool) -> bool {
        // (a page of the user half at S-mode, with SUM: perhaps reached through it; noted, and forgotten when SUM is
        // cleared, `access_changed`; else remembered as any other)
        if user || va >> 63 != 0 || self.st.csr.sstatus & sstatus::SUM == 0 {
            return true;
        }
        if self.sum_pages.len() >= 64 {
            return false;
        }
        self.sum_pages.push(va & !0xfff);
        true
    }
}
