//! The vCPU's block in the module's memory, for every instruction set: the context block's shared words (the
//! instruction set's own are below `ctx::EXC`, from 296 up to `TLB_OFF`), why a unit left, the requests for
//! attention, the remembered translations of guest pages (two tables: user and kernel), the table of recent calls
//! and the cells of the units.

pub mod ctx {
    /// set by a runtime function: 1 = the instruction raised an exception (kept in the runtime), 2 = code was
    /// written, leave after this instruction
    pub const EXC: u64 = 200;
    /// requests from outside (the stop word of `Kick`): bit 0 = stop, bit 1 = look at the interrupts
    pub const ATTN: u64 = 204;
    /// results of runtime functions, and the transfer area of 16-byte accesses
    pub const SCRATCH: u64 = 208;
    /// not 0: the instruction at the program counter is to be run by the reference (the unit does not translate it); `step::SYSCALL`
    /// and `step::SYSRET` say it changes privilege, which the dispatcher may do itself (`Arch::switch_level`). (A word
    /// of its own, not the reason a unit left: a callee's reason is replaced by its caller's.)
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
    /// set by a unit that leaves: the program counter is the target of a call (1) or of a jump out of a function (2)
    pub const CALLT: u64 = 256;
    /// set by a unit that leaves through an indirect jump: its slot + 1
    pub const JSLOT: u64 = 264;
    /// for a unit about to run: where its code is mapped now minus where it was when translated; from a unit that
    /// left through an indirect jump: its own
    pub const DELTA: u64 = 272;
    /// Set by the dispatcher when something asked for attention while interrupts could not be delivered
    pub const DEFER: u64 = 280;
    /// why the unit left (see `why`)
    pub const WHY: u64 = 260;
    /// The table index of the unit that the catching function calls
    pub const ENTER: u64 = 284;
    /// Set by the glue around a store: a write that would change translated code of this vCPU is not
    /// made; EXC becomes 3 (the instruction is to be run by the reference, which writes and has the units dropped)
    pub const NOWRITE: u64 = 288;
    /// where the instruction set's own words may go on after the shared ones (up to `TLB_OFF`)
    pub const OWN: u64 = 296;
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
    /// a place of the unit's function that had not run when it was translated (`Unit::cold`): JSLOT names the unit
    pub const COLD: u32 = 9;
    pub const COUNT: usize = 10;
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
        "a place not translated yet",
    ];
}

/// What the context's STEP word says of the instruction at the program counter.
pub mod step {
    /// the reference runs it
    pub const REFERENCE: u32 = 1;
    /// a system call, and a return from one (x86: SYSCALL, SYSRET to 64-bit code): `Arch::switch_level`
    pub const SYSCALL: u32 = 2;
    pub const SYSRET: u32 = 3;
}

pub const ATTN_STOP: u32 = 1;
pub const ATTN_CHECK: u32 = 2;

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
/// slot. (2048: RISC-V's own words, its vector registers among them, need more than 1024 bytes.)
pub const TLB_OFF: u64 = 2048;
pub const CALLS_OFF: u64 = TLB_OFF + 2 * TLB_BYTES;
pub const CELLS_OFF: u64 = CALLS_OFF + 2 * CALLS_BYTES;
/// (epoch of the last verification: u32; translation count: u32; delta verified with: u64; offset of the unit's
/// table of entries by address: u32; the unit ran since the vCPU last looked: u8, `CELL_USED`)
pub const CELL_BYTES: u64 = 32;
/// Where in a unit's cell its head marks that it ran (the vCPU clears the mark when it looks: `TranslatingVcpu`'s
/// look at what its units' modules are used).
pub const CELL_USED: u64 = 20;
/// The most units there can be (a slot each).
pub const MAX_SLOTS: u64 = 1 << 18;
pub const BLOCK_BYTES: u64 = CELLS_OFF + MAX_SLOTS * CELL_BYTES;
/// The last slots hold the glue, not units: at `GLUE_BASE` the function that calls a unit and catches
/// what is thrown out of it; after it, the functions translated code calls when the inline check of a load or a
/// store misses (one for each number of values passed along).
pub const GLUE_BASE: u64 = MAX_SLOTS - 64;
/// The most general registers a miss passes along; a place with more checks for the exception itself, as before.
pub const GLUE_REGS: u32 = 8;
/// log2 of the size of an entry
pub const TLB_ENTRY_SHIFT: u32 = 5;
pub const TLB_BYTES: u64 = (TLB_SIZE as u64) << TLB_ENTRY_SHIFT;
pub const NO_PAGE: u64 = 1;
pub const EMPTY: TlbEntry = TlbEntry {
    read: NO_PAGE,
    write: NO_PAGE,
    delta: 0,
    _pad: 0,
};
