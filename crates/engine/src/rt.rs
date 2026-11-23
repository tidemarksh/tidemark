//! What translated code shares with the engine: the context block in linear memory, and the runtime functions it
//! calls for what it does not do inline (memory accesses that need the paging structures or a device, division,
//! the flags of an operation).

use std::cell::Cell;
use std::collections::HashMap;

use tm_engine_api::PhysMem;
use tm_isa_x86_64::effect::{Access, Exception};
use tm_isa_x86_64::flags::materialize;
use tm_isa_x86_64::ops::Helper;
use tm_isa_x86_64::paging::{self, PagingMode};
use tm_isa_x86_64::{ArchState, Platform as Machine};

/// Offsets in the context block (one per vCPU, in linear memory).
pub mod ctx {
    pub const GPR: u64 = 0;
    pub const RIP: u64 = 128;
    /// lazy flags record: kind, size (u32 each), a, b, r, x (u64 each)
    pub const FK: u64 = 136;
    pub const FSZ: u64 = 140;
    pub const FA: u64 = 144;
    pub const FB: u64 = 152;
    pub const FR: u64 = 160;
    pub const FX: u64 = 168;
    /// RFLAGS without the arithmetic flags
    pub const RFLAGS_OTHER: u64 = 176;
    pub const FS_BASE: u64 = 184;
    pub const GS_BASE: u64 = 192;
    /// set by a runtime function: 1 = the instruction raised an exception (kept in the runtime), 2 = code was
    /// written, leave after this instruction
    pub const EXC: u64 = 200;
    /// requests from outside (the stop word of `Kick`): bit 0 = stop, bit 1 = look at the interrupts
    pub const ATTN: u64 = 204;
    /// results of runtime functions, and the transfer area of 16-byte accesses
    pub const SCRATCH: u64 = 208;
    /// 1: the instruction at RIP is to be run by the reference (the unit does not translate it)
    pub const STEP: u64 = 240;
    /// depth of nested unit calls
    pub const DEPTH: u64 = 244;
    /// the mapping epoch: a unit runs only if it was verified in this epoch
    pub const EPOCH: u64 = 248;
    /// which entry of the unit to run (0: the function's entry)
    pub const ENTRY: u64 = 252;
    /// set by a unit that leaves: RIP is the target of a call (1) or of a jump out of a function (2)
    pub const CALLT: u64 = 256;
    /// set by a unit that leaves through an indirect jump: its slot + 1
    pub const JSLOT: u64 = 264;
    /// for a unit about to run: where its code is mapped now minus where it was when translated; from a unit that
    /// left through an indirect jump: its own
    pub const DELTA: u64 = 272;
    /// why the unit left (see `why`)
    pub const WHY: u64 = 260;
    pub const XMM: u64 = 320;
    pub const SIZE: u64 = 576;
}

/// Why a unit left for the dispatcher (the context's WHY word).
pub mod why {
    pub const RETURNED: u32 = 0;
    pub const ATTENTION: u32 = 1;
    pub const INDIRECT_JUMP: u32 = 2;
    pub const EXCEPTION: u32 = 3;
    pub const CODE_WRITTEN: u32 = 4;
    pub const CALLEE_LEFT: u32 = 5;
    pub const NOT_RUN: u32 = 6;
    pub const NO_UNIT: u32 = 7;
    pub const REFERENCE: u32 = 8;
    pub const COUNT: usize = 9;
    pub const NAMES: [&str; COUNT] = [
        "returned",
        "attention",
        "indirect jump",
        "exception",
        "code written",
        "callee left",
        "not run",
        "no unit for the target",
        "instruction for the reference",
    ];
}

pub const ATTN_STOP: u32 = 1;
pub const ATTN_CHECK: u32 = 2;

/// A vector or floating-point operation translated code asks the runtime to perform (by its index in
/// [`Runtime::ops`]).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    V(tm_isa_x86_64::ops::VOp),
    I(tm_isa_x86_64::ops::VImm, u8),
    /// shuffle: immediate, element size
    S(u8, u32),
    F(tm_isa_x86_64::ops::FOp),
}

/// A remembered translation of one linear page, as translated code reads it in linear memory. `read` / `write`
/// hold the page's linear address when an access of that kind is known to be allowed and to need nothing more (for
/// a write: the dirty bit is set and the page holds no translated code); otherwise an address no page has.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TlbEntry {
    pub read: u64,
    pub write: u64,
    /// offset of the page in the linear memory minus its linear address
    pub delta: u64,
    pub _pad: u64,
}

/// The table of function entries translated code looks its indirect call targets up in: `CALLS` entries of
/// (linear address, table index + 1, delta), 32 bytes each, in linear memory, one table per privilege level.
pub const CALLS: usize = 4096;
pub const CALLS_BYTES: u64 = CALLS as u64 * 32;

pub const TLB_SIZE: usize = 16384;

/// The block of one vCPU in linear memory, by offsets from its start (which translated code reads once, at the head
/// of a unit: the code itself is the same for every vCPU): the context block, the tables of remembered
/// translations (kernel, user), the tables of call targets (kernel, user), the verification words of the units by
/// slot.
pub const TLB_OFF: u64 = 1024;
pub const CALLS_OFF: u64 = TLB_OFF + 2 * TLB_BYTES;
pub const CELLS_OFF: u64 = CALLS_OFF + 2 * CALLS_BYTES;
/// (epoch of the last verification: u32; translation count: u32; delta verified with: u64; offset of the unit's
/// table of entries by address: u32)
pub const CELL_BYTES: u64 = 32;
/// The most units there can be (a slot each).
pub const MAX_SLOTS: u64 = 1 << 18;
pub const BLOCK_BYTES: u64 = CELLS_OFF + MAX_SLOTS * CELL_BYTES;
/// log2 of the size of an entry
pub const TLB_ENTRY_SHIFT: u32 = 5;
pub const TLB_BYTES: u64 = (TLB_SIZE as u64) << TLB_ENTRY_SHIFT;
const NO_PAGE: u64 = 1;
const EMPTY: TlbEntry = TlbEntry {
    read: NO_PAGE,
    write: NO_PAGE,
    delta: 0,
    _pad: 0,
};

/// What the runtime functions work on while translated code runs. One per vCPU; the engine points [`CURRENT`] at
/// it around a call into translated code.
pub struct Runtime {
    pub mem: PhysMem,
    /// what the vCPUs of the engine share, and which of them this is
    pub world: std::sync::Arc<crate::World>,
    pub me: usize,
    /// base of the linear memory in this process
    pub base: *mut u8,
    /// offset of the context block
    pub ctx: u64,
    /// The architectural state. While translated code runs, only the parts it cannot change are current here (the
    /// system registers, the segment descriptors): what the memory accesses need.
    pub st: ArchState,
    pub machine: *mut dyn Machine,
    /// the exception an instruction raised (the context's EXC word is 1)
    pub pending: Option<Exception>,
    /// physical pages that hold translated code: the units on each, with the bytes of the page they cover
    /// (offsets: first, one past the last)
    pub code_pages: HashMap<u64, Vec<(u32, u16, u16)>>,
    /// the unit translated most recently for a function entry (by linear address); by the physical address of its entry, with the linear
    /// address the entry had when the unit was made
    pub by_pa: HashMap<(u64, u8), (u32, u64)>,
    /// units whose code was written since the dispatcher last looked
    pub dirty_units: Vec<u32>,
    /// Translations the runtime remembers, for kernel-mode and for user-mode accesses: what a processor's TLB
    /// holds. Valid until the system semantics report a flush (`tlb_flush`).
    /// (offsets in linear memory of the two tables, `TLB_BYTES` each)
    pub tlb: [u64; 2],
    /// offsets of the tables of indirect call targets (kernel, user), and the table index of slot 0
    pub calls: [u64; 2],
    pub tbase: u32,
    /// the paging mode the remembered translations were made in
    pub tlb_mode: Option<PagingMode>,
    /// the entries of each table that may hold a translation (so that forgetting all of them is not a pass over
    /// the whole table)
    pub tlb_used: [Vec<u32>; 2],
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

    /// The physical address of each page-bounded piece of an access, in order.
    fn pieces(&mut self, va: u64, len: u64, access: Access) -> Result<[(u64, u64); 2], Exception> {
        let mode = PagingMode::of(&self.st);
        let user = self.st.cpl() == 3;
        let first = (4096 - (va & 0xfff)).min(len);
        let l = paging::walk(&mode, &self.mem, va, access, user)?;
        let mut r = [(l.page | (va & 0xfff), first), (0, 0)];
        if first < len {
            let l2 = paging::walk(&mode, &self.mem, va.wrapping_add(first), access, user)?;
            r[1] = (l2.page, len - first);
        }
        Ok(r)
    }

    fn machine(&mut self) -> &mut dyn Machine {
        // SAFETY: set by the engine for the duration of the run
        unsafe { &mut *self.machine }
    }

    fn read_phys(&mut self, pa: u64, out: &mut [u8]) {
        if self.mem.read(pa, out).is_ok() {
            return;
        }
        let mut k = 0;
        while k < out.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a % *n as u64 == 0 && k + n <= out.len())
                .unwrap();
            let v = self.machine().mmio_read(a, n as u32);
            out[k..k + n].copy_from_slice(&v.to_le_bytes()[..n]);
            k += n;
        }
        // a device was reached: the interrupts may have changed
        unsafe { *self.ctx32(ctx::ATTN) |= ATTN_CHECK };
    }

    fn write_phys(&mut self, pa: u64, data: &[u8]) {
        if let Some(off) = self.mem.locate(pa, data.len() as u64) {
            // (not through the port: the engine itself notices writes to code, just below)
            // SAFETY: `locate` proved the range inside the RAM
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    self.mem.host_ptr().add(off as usize),
                    data.len(),
                )
            };
            self.wrote(pa, data.len() as u64);
            return;
        }
        let mut k = 0;
        while k < data.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a % *n as u64 == 0 && k + n <= data.len())
                .unwrap();
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(&data[k..k + n]);
            self.machine()
                .mmio_write(a, n as u32, u64::from_le_bytes(b));
            k += n;
        }
        unsafe { *self.ctx32(ctx::ATTN) |= ATTN_CHECK };
    }

    /// The operation with this index.
    fn op(&mut self, index: u32) -> Op {
        self.world.ops.read().unwrap()[index as usize]
    }

    /// Guest RAM was written by this vCPU's translated code: if the page holds translated code, this vCPU's units
    /// there are dropped (it leaves translated code after the instruction) and the other vCPUs are told.
    pub fn wrote(&mut self, pa: u64, len: u64) {
        if !self.world.is_code(pa & !0xfff) {
            return;
        }
        if self.code_written(pa, len) && unsafe { *self.ctx32(ctx::EXC) } == 0 {
            unsafe { *self.ctx32(ctx::EXC) = 2 };
        }
        self.world.tell(Some(self.me), pa, len);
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

    fn tlb_entry(&self, user: bool, va: u64) -> *mut TlbEntry {
        let k = (va >> 12) as usize & (TLB_SIZE - 1);
        (self.base.wrapping_add(self.tlb[user as usize] as usize) as *mut TlbEntry).wrapping_add(k)
    }

    /// Forget every remembered translation.
    pub fn tlb_flush(&mut self) {
        for (t, used) in self.tlb.iter().zip(&mut self.tlb_used) {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            if used.len() >= TLB_SIZE {
                // (the list has grown past the table: entries were filled again after single-page flushes)
                for k in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    unsafe { *p.add(k) = EMPTY };
                }
            } else {
                for &k in used.iter() {
                    unsafe { *p.add(k as usize) = EMPTY };
                }
            }
            used.clear();
        }
    }

    /// Every entry of both tables is made empty (when they are created).
    pub fn tlb_init(&mut self) {
        for t in self.tlb {
            let p = self.base.wrapping_add(t as usize) as *mut TlbEntry;
            for k in 0..TLB_SIZE {
                unsafe { *p.add(k) = EMPTY };
            }
        }
    }

    /// Whatever is remembered that lets the physical page `pa` be written directly is forgotten (the page holds
    /// translated code from now on).
    pub fn tlb_unwrite(&mut self, pa: u64) {
        let Some(off) = self.mem.locate(pa & !0xfff, 4096) else {
            return;
        };
        let in_memory = (self.mem.host_ptr() as u64).wrapping_sub(self.base as u64) + off;
        for (t, used) in self.tlb.iter().zip(&self.tlb_used) {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            for &k in used {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                if e.write != NO_PAGE && e.write.wrapping_add(e.delta) == in_memory {
                    e.write = NO_PAGE;
                }
            }
        }
    }

    /// Forget the remembered translations of the page of `va`.
    pub fn tlb_flush_page(&mut self, va: u64) {
        for user in [false, true] {
            // SAFETY: the tables are in the linear memory
            unsafe { *self.tlb_entry(user, va) = EMPTY };
        }
    }

    /// Remember the translation of the page of `va` after an access of `len` bytes inside it succeeded.
    fn tlb_fill(&mut self, va: u64, len: u64, write: bool) {
        if (va & 0xfff) + len > 4096 {
            return;
        }
        let mode = PagingMode::of(&self.st);
        if self.tlb_mode != Some(mode) {
            // (CR3 and the flags the walk depends on are part of the mode)
            self.tlb_flush();
            self.tlb_mode = Some(mode);
        }
        let user = self.st.cpl() == 3;
        // the walk just made has set the accessed (and dirty) bits: this one only reads the result
        let Ok(l) = paging::walk(
            &mode,
            &self.mem,
            va,
            if write { Access::Write } else { Access::Read },
            user,
        ) else {
            return;
        };
        let Some(off) = self.mem.locate(l.page, 4096) else {
            return;
        };
        let page = va & !0xfff;
        let in_memory = (self.mem.host_ptr() as u64).wrapping_sub(self.base as u64) + off;
        // SAFETY: the tables are in the linear memory
        let e = unsafe { &mut *self.tlb_entry(user, va) };
        if e.read != page {
            if e.read == NO_PAGE {
                self.tlb_used[user as usize].push((va >> 12) as u32 & (TLB_SIZE as u32 - 1));
            }
            *e = TlbEntry {
                read: page,
                write: NO_PAGE,
                delta: in_memory.wrapping_sub(page),
                _pad: 0,
            };
        }
        // (a page that holds translated code of any vCPU is never written without the runtime seeing it)
        let code = self.world.is_code(l.page);
        if write && !code {
            e.write = page;
        }
    }

    pub fn read(&mut self, va: u64, out: &mut [u8], access: Access) -> Result<(), Exception> {
        let ps = self.pieces(va, out.len() as u64, access)?;
        let n0 = ps[0].1 as usize;
        self.read_phys(ps[0].0, &mut out[..n0]);
        if ps[1].1 != 0 {
            self.read_phys(ps[1].0, &mut out[n0..]);
        }
        Ok(())
    }

    pub fn write(&mut self, va: u64, data: &[u8]) -> Result<(), Exception> {
        let ps = self.pieces(va, data.len() as u64, Access::Write)?;
        let n0 = ps[0].1 as usize;
        self.write_phys(ps[0].0, &data[..n0]);
        if ps[1].1 != 0 {
            self.write_phys(ps[1].0, &data[n0..]);
        }
        Ok(())
    }
}

/// Load `size & 0xff` bytes (zero-extended). Bit 8 of `size`: the load of a read-modify-write instruction, checked
/// as a write.
#[unsafe(no_mangle)]
pub extern "C" fn rt_load(addr: u64, size: u32) -> u64 {
    let r = rt();
    let n = (size & 0xff) as usize;
    let for_write = size & 0x100 != 0;
    // (translated code has looked at the remembered translations itself: this is the path that walks)
    let mut b = [0u8; 8];
    let access = if for_write {
        Access::Write
    } else {
        Access::Read
    };
    match r.read(addr, &mut b[..n], access) {
        Ok(()) => {
            r.tlb_fill(addr, n as u64, for_write);
            u64::from_le_bytes(b)
        }
        Err(e) => {
            r.raise(e);
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_store(addr: u64, size: u32, value: u64) {
    let r = rt();
    let n = size as usize;
    match r.write(addr, &value.to_le_bytes()[..n]) {
        Ok(()) => r.tlb_fill(addr, n as u64, true),
        Err(e) => r.raise(e),
    }
}

/// 16 bytes between guest memory and the context's scratch area.
#[unsafe(no_mangle)]
pub extern "C" fn rt_load128(addr: u64) {
    let r = rt();
    let mut b = [0u8; 16];
    match r.read(addr, &mut b, Access::Read) {
        Ok(()) => {
            r.tlb_fill(addr, 16, false);
            unsafe {
                std::ptr::copy_nonoverlapping(b.as_ptr(), r.ctx64(ctx::SCRATCH) as *mut u8, 16)
            }
        }
        Err(e) => r.raise(e),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_store128(addr: u64) {
    let r = rt();
    let mut b = [0u8; 16];
    unsafe {
        std::ptr::copy_nonoverlapping(r.ctx64(ctx::SCRATCH) as *const u8, b.as_mut_ptr(), 16)
    };
    match r.write(addr, &b) {
        Ok(()) => r.tlb_fill(addr, 16, true),
        Err(e) => r.raise(e),
    }
}

/// The arithmetic flags of a recorded operation.
#[unsafe(no_mangle)]
pub extern "C" fn rt_flags(kind: u32, size: u32, a: u64, b: u64, r: u64, x: u64) -> u64 {
    materialize(kind, size, a, b, r, x)
}

/// Division (`h`: 0 DivU, 1 DivRemU, 2 DivS, 3 DivRemS), as the semantics define it. A divide error is raised.
#[unsafe(no_mangle)]
pub extern "C" fn rt_div(h: u32, hi: u64, lo: u64, d: u64, size: u32) -> u64 {
    let helper = [Helper::DivU, Helper::DivRemU, Helper::DivS, Helper::DivRemS][h as usize & 3];
    match tm_isa_x86_64::exec::divide(helper, hi, lo, d, size) {
        Some(v) => v,
        None => {
            rt().raise(Exception::new(Exception::DE, None));
            0
        }
    }
}

/// The high 64 bits of the 128-bit product.
#[unsafe(no_mangle)]
pub extern "C" fn rt_mulhi(a: u64, b: u64, signed: u32) -> u64 {
    if signed != 0 {
        (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64
    } else {
        (((a as u128) * (b as u128)) >> 64) as u64
    }
}

/// The table slot of the unit for the function at `va`, or -1. A slot found is also put into the table translated
/// code looks at first, and the context is told where the unit's code is now.
#[unsafe(no_mangle)]
pub extern "C" fn rt_slot(va: u64) -> i32 {
    let r = rt();
    let cpl = r.st.cpl();
    let Ok(l) = paging::walk(
        &PagingMode::of(&r.st),
        &r.mem,
        va,
        Access::Execute,
        cpl == 3,
    ) else {
        return -1;
    };
    match r.by_pa.get(&(l.page | (va & 0xfff), cpl)) {
        Some(&(slot, orig)) => {
            let delta = va.wrapping_sub(orig);
            let table = r.base.wrapping_add(r.calls[(cpl == 3) as usize] as usize) as *mut u64;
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

/// A vector operation on the two 16-byte operands in the scratch area; the result replaces the first.
#[unsafe(no_mangle)]
pub extern "C" fn rt_vop(index: u32) {
    let r = rt();
    let p = r.ctx64(ctx::SCRATCH);
    // SAFETY: the scratch area is 32 bytes of the context block
    let (a, b) = unsafe { ([*p, *p.add(1)], [*p.add(2), *p.add(3)]) };
    let op = r.op(index);
    let v = match op {
        Op::V(op) => tm_isa_x86_64::exec::vop_eval(op, a, b),
        Op::I(op, imm) => tm_isa_x86_64::exec::vimm_eval(op, a, imm),
        Op::S(imm, esize) => tm_isa_x86_64::exec::vshuf_eval(a, b, imm, esize),
        Op::F(_) => unreachable!(),
    };
    unsafe {
        *p = v[0];
        *p.add(1) = v[1];
    }
}

/// A scalar floating-point operation on bit patterns.
#[unsafe(no_mangle)]
pub extern "C" fn rt_fop(index: u32, a: u64, b: u64) -> u64 {
    match rt().op(index) {
        Op::F(op) => tm_isa_x86_64::exec::fop_eval(op, a, b),
        _ => unreachable!(),
    }
}

/// The store of a locked instruction: the `size` bytes at `addr` become `new` if they are `old`. 0: another
/// processor changed them in between (the instruction is executed again); 1: done, or an exception was raised.
#[unsafe(no_mangle)]
pub extern "C" fn rt_cas(addr: u64, size: u32, old: u64, new: u64) -> u32 {
    let r = rt();
    let ps = match r.pieces(addr, size as u64, Access::Write) {
        Ok(ps) => ps,
        Err(e) => {
            r.raise(e);
            return 1;
        }
    };
    if ps[1].1 == 0 {
        if let Ok(done) = r.mem.compare_exchange_unobserved(ps[0].0, size, old, new) {
            if done {
                r.wrote(ps[0].0, size as u64);
                r.tlb_fill(addr, size as u64, true);
            }
            return done as u32;
        }
    }
    // across two pages, or a device: no atomicity to be had
    if let Err(e) = r.write(addr, &new.to_le_bytes()[..size as usize]) {
        r.raise(e);
    }
    1
}
