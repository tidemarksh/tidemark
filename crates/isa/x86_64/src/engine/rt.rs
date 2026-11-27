//! What translated code shares with the engine: the context block in linear memory, and the runtime functions it
//! calls for what it does not do inline (memory accesses that need the paging structures or a device, division,
//! the flags of an operation).

use std::cell::Cell;
use std::collections::HashMap;

use crate::Platform as Machine;
use crate::arch::ArchState;
use crate::effect::{Access, Exception};
use crate::flags::materialize;
use crate::ops::Helper;
use crate::paging::{self, PagingMode};
use tm_engine_api::PhysMem;

/// Offsets in the context block (one per vCPU, in linear memory).
/// The runtime functions a unit imports (module "rt"), in order: names and signatures (exported as `rt_<name>`).
pub const RT_IMPORTS: [(&str, &[wasm_encoder::ValType], &[wasm_encoder::ValType]); 11] = {
    use wasm_encoder::ValType::{I32, I64};
    [
        ("load", &[I64, I32], &[I64]),
        ("store", &[I64, I32, I64], &[]),
        ("load128", &[I64], &[]),
        ("store128", &[I64], &[]),
        ("flags", &[I32, I32, I64, I64, I64, I64], &[I64]),
        ("div", &[I32, I64, I64, I64, I32], &[I64]),
        ("mulhi", &[I64, I64, I32], &[I64]),
        ("slot", &[I64], &[I32]),
        ("vop", &[I32], &[]),
        ("fop", &[I32, I64, I64], &[I64]),
        ("cas", &[I64, I32, I64, I64], &[I32]),
    ]
};

/// The runtime functions with where they are in this process, for a native host (in the browser the page gives the
/// module's exports `rt_*`).
pub fn runtime() -> Vec<tm_engine::host::RtFn> {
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
    RT_IMPORTS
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
    /// the base `swapgs` exchanges with the GS base (the MSR KERNEL_GS_BASE)
    pub const KGS_BASE: u64 = 296;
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
    /// the same for the units of kernel code (2026-11-23): a write of CR3 does not move it while every kernel unit's
    /// code is on global pages, whose translations a write of CR3 leaves in place
    pub const EPOCH_K: u64 = 268;
    /// which entry of the unit to run (0: the function's entry)
    pub const ENTRY: u64 = 252;
    /// set by a unit that leaves: RIP is the target of a call (1) or of a jump out of a function (2)
    pub const CALLT: u64 = 256;
    /// set by a unit that leaves through an indirect jump: its slot + 1
    pub const JSLOT: u64 = 264;
    /// for a unit about to run: where its code is mapped now minus where it was when translated; from a unit that
    /// left through an indirect jump: its own
    pub const DELTA: u64 = 272;
    /// form I: set by the dispatcher when something asked for attention while interrupts could not be delivered
    pub const DEFER: u64 = 280;
    /// why the unit left (see `why`)
    pub const WHY: u64 = 260;
    /// TRIAL E2: the table index of the unit that the catching function calls
    pub const ENTER: u64 = 284;
    /// TRIAL E2: set by the glue around a store: a write that would change translated code of this vCPU is not
    /// made; EXC becomes 3 (the instruction is to be run by the reference, which writes and has the units dropped)
    pub const NOWRITE: u64 = 288;
    /// TRIAL (`COLD_OUT`): set by a unit's first function when it has entered its second function a number of times:
    /// that unit's slot + 1, and where its code is now relative to where it was translated (the dispatcher counts
    /// one such report towards translating the unit again)
    pub const COLD_SLOT: u64 = 304;
    pub const COLD_DELTA: u64 = 312;
    /// the six segment selectors (u16 each, in the order of `seg`) and CR2, as the dispatcher last set them: translated
    /// code reads them (2026-11-24)
    pub const SEL: u64 = 576;
    pub const CR2: u64 = 592;
    /// TRIAL E2 (count): exceptions thrown by the glue
    pub const THROWN: u64 = 744;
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

/// COUNT (2026-11-24): the runtime counts its flag computations by kind of record (per processor).
pub const COUNT_FLAGS: bool = false;

pub const ATTN_STOP: u32 = 1;
pub const ATTN_CHECK: u32 = 2;

/// A vector or floating-point operation translated code asks the runtime to perform (by its index in
/// [`Runtime::ops`]).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    V(crate::ops::VOp),
    I(crate::ops::VImm, u8),
    /// shuffle: immediate, element size
    S(u8, u32),
    F(crate::ops::FOp),
}

/// A remembered translation of one linear page, as translated code reads it in linear memory. `read` / `write`
/// hold the page's linear address when an access of that kind is known to be allowed and to need nothing more (for
/// a write: the dirty bit is set and the page holds no translated code); otherwise an address no page has.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TlbEntry {
    pub read: u64,
    pub write: u64,
    /// the page's place in the guest's memory (memory 1) minus its linear address
    pub delta: u64,
    pub _pad: u64,
}

/// The table of function entries translated code looks its indirect call targets up in: `CALLS` entries of
/// (linear address, table index + 1, delta), 32 bytes each, in linear memory, one table per privilege level.
pub const CALLS: usize = 4096;
pub const CALLS_BYTES: u64 = CALLS as u64 * 32;

pub const TLB_SIZE: usize = 262144;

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
/// TRIAL E2: the last slots hold the glue, not units: at `GLUE_BASE` the function that calls a unit and catches
/// what is thrown out of it; after it, the functions translated code calls when the inline check of a load or a
/// store misses (one for each number of values passed along).
pub const GLUE_BASE: u64 = MAX_SLOTS - 64;
/// The most general registers a miss passes along; a place with more checks for the exception itself, as before.
pub const GLUE_REGS: u32 = 8;
/// log2 of the size of an entry
pub const TLB_ENTRY_SHIFT: u32 = 5;
pub const TLB_BYTES: u64 = (TLB_SIZE as u64) << TLB_ENTRY_SHIFT;
pub const NO_PAGE: u64 = 1;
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
    pub world: std::sync::Arc<super::World>,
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
    /// guest RAM accesses made for translated code by the runtime (not inline)
    pub slow_accesses: u64,
    /// how often each of the operations translated code refers to by index (`World::ops`) was asked for
    pub op_counts: Vec<u64>,
    /// accesses that reached the runtime: crossing a page boundary; a write to a page that holds translated code;
    /// to a device; the rest (the translation was not remembered, or not for writing)
    pub miss_cross: u64,
    pub miss_code: u64,
    pub miss_device: u64,
    pub miss_fill: u64,
    /// of those: the entry held another page; the entry had the page, but not for writing
    pub miss_conflict: u64,
    pub miss_upgrade: u64,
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
    /// COUNT (2026-11-24): accesses to devices from translated code and the first stage, and those after which an
    /// interrupt was pending for this processor
    pub device_accesses: [u64; 2],
    pub tlb_used: [Vec<u32>; 2],
    /// The same for the entries of global pages, which a write of CR3 leaves alone. (2026-11-23: they were in the
    /// one list, and every write of CR3 went through all of them: the kernel's table fills up with global pages.
    /// Measured, Go at 16 processors, second run: 24% of the processors' time was in `apply_effects`, about a
    /// millisecond a flush.) What holds: the index of every entry in use that is not of a global page is in
    /// `tlb_used`, that of every entry of a global page in `tlb_used_global`; either list may also name entries
    /// that are empty by now or of the other kind.
    pub tlb_used_global: [Vec<u32>; 2],
    /// (2026-11-23) By table: a bit for each physical page (by its number) that some entry of the table may let be
    /// written: set when an entry is given the right to write, cleared when the page's entries have been looked
    /// through, or the table emptied. When a page gets code, every vCPU drops what lets it write the page
    /// directly; that went through every entry in use, for every such page (the kernel's table fills up with the
    /// direct mapping). Measured, Go at 16 processors, second run: 3.8% of the processors' time. With the bit, a
    /// vCPU that never wrote the page looks at nothing.
    pub tlb_wrote: [Vec<u64>; 2],
    /// COUNT: entries replaced because they had their page at another place than the walk just made
    pub fill_moved: u64,
    /// (engine-gc) pages holding code that were written since engine-gc last looked
    pub gc_written: Vec<u64>,
    /// COUNT (2026-11-24, `COUNT_FLAGS`): calls of `rw_flags` by the kind of the record
    pub flag_calls: [u64; 12],
    /// (2026-11-24) the walk of the last access that went the slow way (its page, privilege, paging mode, whether it
    /// was for a write, the result): `tlb_fill` after that access uses it instead of walking again; and how often
    pub last_leaf: Option<(u64, bool, PagingMode, bool, paging::Leaf)>,
    pub fill_reused: u64,
    /// (2026-11-23) By table: some entry in use was filled from a 2 MiB mapping; the 1 GiB regions (address >> 30)
    /// some entry was filled from a 1 GiB mapping of. An entry holds one 4 KiB piece of such a mapping (`_pad` bit
    /// 1: of 2 MiB, bit 2: of 1 GiB). INVLPG of any address of the mapping ends them all (Intel SDM 4.10.4.1: "if
    /// the paging structures map the linear address using a page larger than 4 KBytes and there are multiple TLB
    /// entries for that page, the instruction invalidates all of them"): Linux flushes a 2 MiB page with one
    /// INVLPG. Only the one 4 KiB entry was ended before: the other 511 kept pointing at the page's old place
    /// after it was moved (transparent huge pages are on in the test system, and its memory is compacted).
    /// Found by a run that did not end: a LOCK DEC read the old place through such an entry and compared with the
    /// new place, for ever.
    pub tlb_2m: [bool; 2],
    pub tlb_1g: [Vec<u64>; 2],
    /// COUNT: entries ended by INVLPG beyond the one of the address: [pieces of 2 MiB mappings, of 1 GiB mappings]
    pub ended_large: [u64; 2],
    /// what the vCPU's thread is doing (see `Peer`)
    pub state: std::sync::Arc<super::Apart>,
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
        self.last_leaf = Some((va & !0xfff, user, mode, access == Access::Write, l));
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
        self.after_device();
    }

    /// A device was reached from translated code: the interrupts may have changed. If one is pending for this
    /// processor now, the unit is asked to leave (the dispatcher delivers it, or tells the code that one waits).
    /// (2026-11-24: attention was asked for after every access to a device. Counted, Go at 16 processors: the
    /// short path ended 52 M times for attention, and 4.3 M interrupts were taken: most accesses to the local APIC
    /// (the timer, the end of an interrupt, an interrupt sent to another processor) leave nothing pending here.
    /// Whoever raises an interrupt for another processor asks for that processor's attention itself.)
    fn after_device(&mut self) {
        self.device_accesses[0] += 1;
        if self.machine().pending_interrupt().is_some() {
            self.device_accesses[1] += 1;
            unsafe { *self.ctx32(ctx::ATTN) |= ATTN_CHECK };
        }
    }

    fn write_phys(&mut self, pa: u64, data: &[u8]) {
        // TRIAL E2: asked not to write translated code (the glue's store)
        if unsafe { *self.ctx32(ctx::NOWRITE) } != 0
            && self.world.is_code(pa & !0xfff)
            && self.overlaps_code(pa, data.len() as u64)
        {
            unsafe { *self.ctx32(ctx::EXC) = 3 };
            return;
        }
        if let Some(off) = self.mem.locate(pa, data.len() as u64) {
            // (not through the port: the engine itself notices writes to code, just below)
            self.mem.write_store(off, data);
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
        self.after_device();
    }

    /// The operation with this index (counted).
    fn op(&mut self, index: u32) -> Op {
        if self.op_counts.len() <= index as usize {
            self.op_counts.resize(index as usize + 1, 0);
        }
        self.op_counts[index as usize] += 1;
        self.world.ops.read().unwrap()[index as usize]
    }

    /// Guest RAM was written by this vCPU's translated code: if the page holds translated code, this vCPU's units
    /// there are dropped (it leaves translated code after the instruction) and the other vCPUs are told.
    pub fn wrote(&mut self, pa: u64, len: u64) {
        if !self.world.is_code(pa & !0xfff) {
            return;
        }
        // (engine-gc: its units' pages are marked as code too)
        self.gc_written.push(pa & !0xfff);
        if self.code_written(pa, len) && unsafe { *self.ctx32(ctx::EXC) } == 0 {
            unsafe { *self.ctx32(ctx::EXC) = 2 };
        }
        self.world.tell(Some(self.me), pa, len);
    }

    /// Whether a write of `len` bytes at `pa` (inside one page) overlaps the code of a unit of this vCPU.
    fn overlaps_code(&self, pa: u64, len: u64) -> bool {
        let Some(units) = self.code_pages.get(&(pa & !0xfff)) else {
            return false;
        };
        let (lo, hi) = (pa & 0xfff, (pa & 0xfff) + len);
        units
            .iter()
            .any(|&(_, first, end)| lo < end as u64 && (first as u64) < hi)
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
        for ((t, used), global) in self
            .tlb
            .iter()
            .zip(&mut self.tlb_used)
            .zip(&mut self.tlb_used_global)
        {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            if used.len() + global.len() >= TLB_SIZE {
                // (the lists have grown past the table: entries were filled again after single-page flushes)
                for k in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    unsafe { *p.add(k) = EMPTY };
                }
            } else {
                for &k in used.iter().chain(global.iter()) {
                    unsafe { *p.add(k as usize) = EMPTY };
                }
            }
            used.clear();
            global.clear();
        }
        for w in &mut self.tlb_wrote {
            w.fill(0);
        }
        self.tlb_2m = [false; 2];
        for r in &mut self.tlb_1g {
            r.clear();
        }
    }

    /// Forget the remembered translations that are not of global pages (a write of CR3). Only the entries filled
    /// since the last time are looked at.
    pub fn tlb_flush_nonglobal(&mut self) {
        for ((t, used), global) in self
            .tlb
            .iter()
            .zip(&mut self.tlb_used)
            .zip(&mut self.tlb_used_global)
        {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            for &k in used.iter() {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                // (an entry of a global page here was filled over one that was not: its index is in the other list)
                if e.read != NO_PAGE && e._pad & 1 == 0 {
                    *e = EMPTY;
                }
            }
            used.clear();
            if global.len() >= 2 * TLB_SIZE {
                // (the list of global entries has grown past the table, by entries filled again after single-page
                // flushes: it is made anew from the table)
                global.clear();
                for k in 0..TLB_SIZE {
                    let e = unsafe { &*p.add(k) };
                    if e.read != NO_PAGE && e._pad & 1 != 0 {
                        global.push(k as u32);
                    }
                }
            }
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
        // (the page's place in the guest's memory, as the entries say it)
        let in_memory = self.mem.store_at() + off;
        let pfn = (pa >> 12) as usize;
        for n in 0..2 {
            // (a page beyond the bits is looked for as before)
            if self.tlb_wrote[n]
                .get(pfn >> 6)
                .is_some_and(|w| w >> (pfn & 63) & 1 == 0)
            {
                continue;
            }
            let p = self.base.wrapping_add(self.tlb[n] as usize) as *mut TlbEntry;
            for &k in self.tlb_used[n]
                .iter()
                .chain(self.tlb_used_global[n].iter())
            {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                if e.write != NO_PAGE && e.write.wrapping_add(e.delta) == in_memory {
                    e.write = NO_PAGE;
                }
            }
            // (every entry in use is in one of the two lists: none lets the page be written now)
            if let Some(w) = self.tlb_wrote[n].get_mut(pfn >> 6) {
                *w &= !(1 << (pfn & 63));
            }
        }
    }

    /// Forget the remembered translations of the page of `va`.
    pub fn tlb_flush_page(&mut self, va: u64) {
        for n in 0..2 {
            let p = self.base.wrapping_add(self.tlb[n] as usize) as *mut TlbEntry;
            // SAFETY: the tables are in the linear memory
            unsafe { *self.tlb_entry(n == 1, va) = EMPTY };
            if self.tlb_2m[n] {
                // the 512 places the pieces of the 2 MiB region of `va` have in the table
                let first = (va >> 12) & !511;
                for i in 0..512u64 {
                    let e = unsafe { &mut *p.add((first + i) as usize & (TLB_SIZE - 1)) };
                    if e.read != NO_PAGE && e._pad & 2 != 0 && e.read >> 21 == va >> 21 {
                        *e = EMPTY;
                        self.ended_large[0] += 1;
                    }
                }
            }
            if self.tlb_1g[n].contains(&(va >> 30)) {
                for &k in self.tlb_used[n]
                    .iter()
                    .chain(self.tlb_used_global[n].iter())
                {
                    let e = unsafe { &mut *p.add(k as usize) };
                    if e.read != NO_PAGE && e._pad & 4 != 0 && e.read >> 30 == va >> 30 {
                        *e = EMPTY;
                        self.ended_large[1] += 1;
                    }
                }
            }
        }
    }

    /// Remember the translation of the page of `va` after an access of `len` bytes inside it succeeded.
    pub(crate) fn tlb_fill(&mut self, va: u64, len: u64, write: bool) {
        if (va & 0xfff) + len > 4096 {
            self.miss_cross += 1;
            return;
        }
        let mode = PagingMode::of(&self.st);
        if self.tlb_mode != Some(mode) {
            // (the flags the walk depends on are part of the mode; form X: a change of CR3 alone has been dealt with
            // when it was written: the non-global translations were forgotten then)
            if self.tlb_mode.map(|m| PagingMode { cr3: 0, ..m })
                != Some(PagingMode { cr3: 0, ..mode })
            {
                self.tlb_flush();
            }
            self.tlb_mode = Some(mode);
        }
        let user = self.st.cpl() == 3;
        // the walk just made has set the accessed (and dirty) bits: this one only reads the result (2026-11-24: the
        // result is taken from that walk when it was of this page; it walked again on every access that missed)
        let l = match self.last_leaf.take() {
            Some((p, u, m, w, l))
                if p == va & !0xfff && u == user && m == mode && (w || !write) =>
            {
                self.fill_reused += 1;
                l
            }
            _ => match paging::walk(
                &mode,
                &self.mem,
                va,
                if write { Access::Write } else { Access::Read },
                user,
            ) {
                Ok(l) => l,
                Err(_) => return,
            },
        };
        let Some(off) = self.mem.locate(l.page, 4096) else {
            self.miss_device += 1;
            return;
        };
        let page = va & !0xfff;
        // (the page's place in the guest's memory: translated code reaches it in memory 1, design/memory-ja.md 0.2)
        let in_memory = self.mem.store_at() + off;
        // SAFETY: the tables are in the linear memory
        let e = unsafe { &mut *self.tlb_entry(user, va) };
        // (2026-11-23) An entry of this very page that has it at another place than the walk just made: the paging
        // structures were changed by another processor, and the interrupt that will have this one forget the page
        // has not been taken yet. The entry is replaced. Before, it was kept and, on a write, given the right to
        // write: until the interrupt, this processor's writes then went to the page's old place. The commonest
        // case: the page is the shared page of zeros (this processor has only read it), another thread writes it
        // first and gets a page of its own, this processor writes next: its writes went into the page of zeros,
        // were lost, and showed in every memory not yet written of every process. One processor alone never has
        // such an entry (the fault that changes the structures is its own, and it forgets the page in it). Found
        // through Node at 4 processors: V8's objects moved by its GC were still pointed at (a lost write to its
        // sets of remembered slots), about once in 10 starts.
        let moved = e.read == page && e.delta != in_memory.wrapping_sub(page);
        if moved {
            self.fill_moved += 1;
        }
        if e.read != page || moved {
            let k = (va >> 12) as u32 & (TLB_SIZE as u32 - 1);
            if e.read != NO_PAGE {
                self.miss_conflict += 1;
                // (filled over an entry of the other kind: the index goes into this kind's list too)
                if (e._pad & 1 != 0) != l.global {
                    if l.global {
                        self.tlb_used_global[user as usize].push(k)
                    } else {
                        self.tlb_used[user as usize].push(k)
                    }
                }
            } else if l.global {
                self.tlb_used_global[user as usize].push(k);
            } else {
                self.tlb_used[user as usize].push(k);
            }
            // (form X: `_pad` bit 0: the page is global, so a write of CR3 does not end the translation)
            // (bit 1, bit 2: a piece of a 2 MiB, of a 1 GiB mapping: see `tlb_2m`)
            let piece = if l.size >= 1 << 30 {
                4
            } else if l.size > 4096 {
                2
            } else {
                0
            };
            if piece == 2 {
                self.tlb_2m[user as usize] = true;
            } else if piece == 4 && !self.tlb_1g[user as usize].contains(&(page >> 30)) {
                self.tlb_1g[user as usize].push(page >> 30);
            }
            *e = TlbEntry {
                read: page,
                write: NO_PAGE,
                delta: in_memory.wrapping_sub(page),
                _pad: l.global as u64 | piece,
            };
            // (an entry emptied by a single-page flush and filled again is named twice: a list that has grown to
            // twice the table is made anew from the table, which has the new entry by now)
            if self.tlb_used[user as usize].len() >= 2 * TLB_SIZE
                || self.tlb_used_global[user as usize].len() >= 2 * TLB_SIZE
            {
                let p = self.base.wrapping_add(self.tlb[user as usize] as usize) as *const TlbEntry;
                let (used, global) = (
                    &mut self.tlb_used[user as usize],
                    &mut self.tlb_used_global[user as usize],
                );
                used.clear();
                global.clear();
                for j in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    let x = unsafe { &*p.add(j) };
                    if x.read != NO_PAGE {
                        if x._pad & 1 != 0 {
                            global.push(j as u32)
                        } else {
                            used.push(j as u32)
                        }
                    }
                }
            }
        } else if write {
            self.miss_upgrade += 1;
        }
        // (a page that holds translated code of any vCPU is never written without the runtime seeing it)
        let code = self.world.is_code(l.page);
        // (form X: a page that is writable and already dirty can be written with no change to its entry: the read
        // gives the right to write at once, instead of a second walk at the first write)
        if (write || (l.writable && l.dirty)) && !code {
            e.write = page;
            let pfn = (l.page >> 12) as usize;
            if let Some(w) = self.tlb_wrote[user as usize].get_mut(pfn >> 6) {
                *w |= 1 << (pfn & 63);
            }
        }
        if write && code {
            self.miss_code += 1;
        } else {
            self.miss_fill += 1;
        }
    }

    pub fn read(&mut self, va: u64, out: &mut [u8], access: Access) -> Result<(), Exception> {
        let before = self.state.swap(2, std::sync::atomic::Ordering::Relaxed);
        let r = self.read_(va, out, access);
        self.state
            .store(before, std::sync::atomic::Ordering::Relaxed);
        r
    }
    fn read_(&mut self, va: u64, out: &mut [u8], access: Access) -> Result<(), Exception> {
        self.slow_accesses += 1;
        let ps = self.pieces(va, out.len() as u64, access)?;
        let n0 = ps[0].1 as usize;
        self.read_phys(ps[0].0, &mut out[..n0]);
        if ps[1].1 != 0 {
            self.read_phys(ps[1].0, &mut out[n0..]);
        }
        Ok(())
    }

    pub fn write(&mut self, va: u64, data: &[u8]) -> Result<(), Exception> {
        let before = self.state.swap(2, std::sync::atomic::Ordering::Relaxed);
        let r = self.write_(va, data);
        self.state
            .store(before, std::sync::atomic::Ordering::Relaxed);
        r
    }
    fn write_(&mut self, va: u64, data: &[u8]) -> Result<(), Exception> {
        self.slow_accesses += 1;
        let ps = self.pieces(va, data.len() as u64, Access::Write)?;
        let n0 = ps[0].1 as usize;
        self.write_phys(ps[0].0, &data[..n0]);
        if ps[1].1 != 0 && unsafe { *self.ctx32(ctx::EXC) } != 3 {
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
    if COUNT_FLAGS {
        if let Some(c) = rt().flag_calls.get_mut(kind as usize) {
            *c += 1;
        }
    }
    materialize(kind, size, a, b, r, x)
}

/// Division (`h`: 0 DivU, 1 DivRemU, 2 DivS, 3 DivRemS), as the semantics define it. A divide error is raised.
#[unsafe(no_mangle)]
pub extern "C" fn rt_div(h: u32, hi: u64, lo: u64, d: u64, size: u32) -> u64 {
    let helper = [Helper::DivU, Helper::DivRemU, Helper::DivS, Helper::DivRemS][h as usize & 3];
    match crate::exec::divide(helper, hi, lo, d, size) {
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
        Op::V(op) => crate::exec::vop_eval(op, a, b),
        Op::I(op, imm) => crate::exec::vimm_eval(op, a, imm),
        Op::S(imm, esize) => crate::exec::vshuf_eval(a, b, imm, esize),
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
    // (form I: the time-stamp counter and its auxiliary word, for rdtsc and rdtscp in translated code)
    if index >= u32::MAX - 1 {
        let r = rt();
        if index == u32::MAX - 1 {
            return r.st.sys.tsc_aux & 0xffff_ffff;
        }
        // SAFETY: the machine is set while translated code runs
        let machine = unsafe { &mut *r.machine };
        return crate::sys::msr::tsc(&r.st, machine);
    }
    match rt().op(index) {
        Op::F(op) => crate::exec::fop_eval(op, a, b),
        _ => unreachable!(),
    }
}

/// The store of a locked instruction: the `size` bytes at `addr` become `new` if they are `old`. 0: another
/// processor changed them in between (the instruction is executed again); 1: done, or an exception was raised.
#[unsafe(no_mangle)]
pub extern "C" fn rt_cas(addr: u64, size: u32, old: u64, new: u64) -> u32 {
    let r = rt();
    r.slow_accesses += 1;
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
