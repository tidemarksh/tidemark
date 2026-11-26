//! The block of one vCPU in linear memory, which translated code reads and writes: the context block, the tables of
//! remembered translations, the tables of call targets, the verification words of the units. Each instruction set
//! adds its own words to the context block (its registers, its PC) around the ones shared here, which every
//! instruction set's dispatcher and translated code use the same way.

/// The context block's words that do not depend on the instruction set (offsets from the block's start). The
/// instruction set's own words are below [`ctx::EXC`] and from [`ctx::OWN`] up to [`TLB_OFF`].
pub mod ctx {
    /// set by a runtime function: 1 = the instruction raised an exception (kept in the runtime), 2 = code was
    /// written, leave after this instruction
    pub const EXC: u64 = 200;
    /// requests from outside (the stop word of `Kick`): bit 0 = stop, bit 1 = look at the interrupts
    pub const ATTN: u64 = 204;
    /// results of runtime functions, and the transfer area of 16-byte accesses
    pub const SCRATCH: u64 = 208;
    /// 1: the instruction at the PC is to be run by the reference (the unit does not translate it)
    pub const STEP: u64 = 240;
    /// depth of nested unit calls
    pub const DEPTH: u64 = 244;
    /// the mapping epoch: a unit runs only if it was verified in this epoch
    pub const EPOCH: u64 = 248;
    /// which entry of the unit to run (0: the function's entry)
    pub const ENTRY: u64 = 252;
    /// set by a unit that leaves: the PC is the target of a call (1) or of a jump out of a function (2)
    pub const CALLT: u64 = 256;
    /// why the unit left (see `why`)
    pub const WHY: u64 = 260;
    /// set by a unit that leaves through an indirect jump: its slot + 1
    pub const JSLOT: u64 = 264;
    /// for a unit about to run: where its code is mapped now minus where it was when translated; from a unit that
    /// left through an indirect jump: its own
    pub const DELTA: u64 = 272;
    /// where the instruction set's own words may go on after the shared ones (up to `TLB_OFF`)
    pub const OWN: u64 = 280;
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

/// A remembered translation of one linear page, as translated code reads it in linear memory. `read` / `write`
/// hold the page's linear address when an access of that kind is known to be allowed and to need nothing more (for
/// a write: the page is writable now and holds no translated code); otherwise an address no page has.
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
/// table of entries by address: u64)
pub const CELL_BYTES: u64 = 32;
/// The most units there can be (a slot each).
pub const MAX_SLOTS: u64 = 1 << 18;
pub const BLOCK_BYTES: u64 = CELLS_OFF + MAX_SLOTS * CELL_BYTES;
/// log2 of the size of an entry
pub const TLB_ENTRY_SHIFT: u32 = 5;
pub const TLB_BYTES: u64 = (TLB_SIZE as u64) << TLB_ENTRY_SHIFT;
/// What an entry holds for no page.
pub const NO_PAGE: u64 = 1;
pub const EMPTY: TlbEntry = TlbEntry {
    read: NO_PAGE,
    write: NO_PAGE,
    delta: 0,
    _pad: 0,
};
