//! A unit as a wasm function.
//!
//! The guest's general registers and the record of the last flag-setting operation live in wasm locals for the
//! whole activation of the unit. They are written to the context block only where someone else must see them: at
//! a call to another unit (the callee reads and writes the context) and when the unit leaves. Control flow inside
//! the unit is structured wasm control flow; there is no dispatch loop.

use iced_x86::{FlowControl, Instruction};
use wasm_encoder::{BlockType, Encode, Instruction as W, MemArg, ValType};

use super::rt::RT_IMPORTS;
use super::rt::{
    CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF, GLUE_BASE, GLUE_REGS, Op, TLB_BYTES,
    TLB_ENTRY_SHIFT, TLB_OFF, TLB_SIZE, ctx, why,
};
use super::unit::{Shape, Unit, shape, successors};
use crate::arch::rflags;
use crate::flags::FlagKind;
use crate::ops::{Bin, Cmp, Cond, FOp, Flow, Helper, Ops, RepCond, Un, VImm, VOp};
use crate::sem;
use tm_engine::host::{EXITED, RETURNED};
use tm_engine::wasm::{GUEST_MAX_PAGES, ga};

/// Deepest nesting of unit calls: beyond it a call goes through the dispatcher (which starts again at depth 0).
pub const MAX_DEPTH: i32 = 200;

// locals
const L_GPR: u32 = 0;
const L_FK: u32 = 16;
const L_FSZ: u32 = 17;
const L_FA: u32 = 18;
const L_FB: u32 = 19;
const L_FR: u32 = 20;
const L_FX: u32 = 21;
const L_STATUS: u32 = 22;
const L_LEAVE: u32 = 23;
const L_E: u32 = 24;
const L_RIP: u32 = 25;
const T64: u32 = 26;
// (Measured over a Linux boot: 99.9% of the instructions use at most 16 i64 temporaries, none more than 4 i32.
// An instruction that needs more is left to the reference. Each local costs the compiler's first tier at every
// join of control flow, used or not.)
const N64: u32 = 32;
const T32: u32 = T64 + N64;
const N32: u32 = 16;
const TX: u32 = T32 + N32;
const NX: u32 = 12;
/// which entry of the unit to continue at (set from the context at the head, and before a branch to the head)
const L_ENTRY: u32 = TX + NX;
/// set before a branch to a shared exit: why the unit is left
const L_WHY: u32 = L_ENTRY + 1;
/// the start of this vCPU's block in linear memory (read from the instance at the head: the code is the same for
/// every vCPU)
const L_CTX: u32 = L_ENTRY + 2;
/// where the unit's code is mapped now, minus where it was when it was translated (the same code is mapped at
/// different addresses in different processes; one translation serves them all)
const L_DELTA: u32 = L_ENTRY + 3;
/// TRIAL (one stack check per activation): 1 if the part of the stack this activation can reach through rsp is in
/// one page that may be written directly; then `L_SDELTA` is that page's place minus its address.
/// TEMP: count (in spare words of the context block) what takes which path
const COUNT: bool = false;
const L_SOK: u32 = L_ENTRY + 4;
const L_SDELTA: u32 = L_ENTRY + 5;
/// TRIAL (one check per assignment of a base register): for up to `NB` registers of the unit, whether what the
/// unit reaches through the register plus a constant is in one page that is remembered (`L_ROK + 2k`), and that
/// page's place minus its address (`L_ROK + 2k + 1`). Brought up to date wherever the register's local is written.
/// (2026-11-25, design M1: on, with the place of the value (`h`) kept instead of the difference, and what is checked
/// carried across blocks; see `b_validate`, `direct`, `b_val_in`)
const NB: usize = 0;
const L_BE: u32 = L_ENTRY + 6;
const L_ROK: u32 = L_ENTRY + 7;
const L_BA: u32 = L_ROK + 2 * NB as u32;

/// What emitted code is for (for the report of where the bytes go).
pub const CATS: [&str; 9] = [
    "the instruction itself",
    "memory access (check and miss path)",
    "registers: loaded at first use",
    "leaving the unit and attention checks",
    "the flags record",
    "calls, jumps to other units, the head",
    "registers: made to agree where paths join",
    "registers: written before a call or jump to another unit",
    "registers: written where the unit is left",
];

/// (2026-11-24) A read of a segment selector into a general register (any privilege level), or of CR2 (privilege
/// level 0: in user code it faults, and the reference runs it): translated code reads them from the context block.
/// Counted, Go at 16 processors: 9.3 M `mov ax,fs` and 3.3 M `mov rax,cr2` in kernel code were run by the reference.
pub fn reads_sel_or_cr2(i: &Instruction) -> bool {
    use iced_x86::{Mnemonic, OpKind, Register};
    i.mnemonic() == Mnemonic::Mov
        && i.op_count() == 2
        && i.op0_kind() == OpKind::Register
        && i.op1_kind() == OpKind::Register
        && i.op0_register().is_gpr()
        && (i.op1_register().is_segment_register() || i.op1_register() == Register::CR2)
}

/// (2026-11-24) the kind of the flags record is met at merge blocks (see `tree`)
const MERGE_MEET: bool = true;

/// COUNT (2026-11-25, design M1): the memory accesses of translated code by whether their base register has been
/// checked before in the unit (on every way here, not written since, no call between), and the other kinds; counted
/// at run time into the context block from `M1_OFF` (8 words, see `M1_NAMES`).
pub const M1_COUNT: bool = false;
/// COUNT (2026-11-25, region counts, `derivation-20261125-ja.md` 9 節の 1): every block adds its guest instructions to
/// its unit's word at offset 24 of the unit's cell (per vCPU); the report lists the units by that count.
pub const REGION_COUNT: bool = false;
pub const M1_OFF: u64 = 800;
pub const M1_NAMES: [&str; 8] = [
    "first check of the base register's value",
    "the base register's value was checked before (on every way here)",
    "with an index register",
    "no base register (absolute or rip-relative)",
    "fs or gs segment",
    "rsp as the base",
    "uses of a checked register's value as data",
    "constant added to a checked register (lea r,[r+k], add/sub r,k)",
];

/// One instruction's step of the M1 count: the counts per kind, and the registers checked as bases after it.
pub fn m1_step(
    i: &Instruction,
    avail: &mut u16,
    f: &mut iced_x86::InstructionInfoFactory,
) -> [u32; 8] {
    use iced_x86::{Mnemonic, OpAccess, OpKind, Register};
    let mut c = [0u32; 8];
    if matches!(
        i.flow_control(),
        FlowControl::Call | FlowControl::IndirectCall
    ) {
        *avail = 0;
    }
    let info = f.info(i);
    let mut bases = 0u16;
    for m in info.used_memory() {
        if matches!(m.access(), OpAccess::NoMemAccess) {
            continue;
        }
        if i.is_string_instruction() || m.index() != Register::None {
            c[2] += 1;
        } else if matches!(m.segment(), Register::FS | Register::GS) {
            c[4] += 1;
        } else if !m.base().is_gpr64() {
            c[3] += 1;
        } else if m.base() == Register::RSP {
            c[5] += 1;
        } else {
            let r = m.base().number();
            if *avail >> r & 1 != 0 {
                c[1] += 1;
            } else {
                c[0] += 1;
            }
            bases |= 1 << r;
        }
    }
    // reads of a checked register's value other than as a base
    let mut read = 0u16;
    let mut written = 0u16;
    for u in info.used_registers() {
        let r = u.register();
        if !r.is_gpr() {
            continue;
        }
        let n = r.full_register().number();
        if n >= 16 {
            continue;
        }
        match u.access() {
            OpAccess::Read | OpAccess::CondRead => read |= 1 << n,
            OpAccess::ReadWrite | OpAccess::ReadCondWrite => {
                read |= 1 << n;
                written |= 1 << n;
            }
            OpAccess::Write | OpAccess::CondWrite => written |= 1 << n,
            _ => {}
        }
    }
    // (iced lists a memory operand's base among the registers read)
    let data = read & !(bases & !written);
    c[6] += (data & *avail).count_ones();
    // a constant added to a register keeps it checked, at a known offset (SW1)
    let const_add = |i: &Instruction| -> Option<usize> {
        let r0 = i.op0_register();
        if !r0.is_gpr64() {
            return None;
        }
        match i.mnemonic() {
            Mnemonic::Lea if i.memory_base() == r0 && i.memory_index() == Register::None => {
                Some(r0.number())
            }
            Mnemonic::Add | Mnemonic::Sub
                if i.op_count() == 2
                    && matches!(
                        i.op1_kind(),
                        OpKind::Immediate8
                            | OpKind::Immediate8to64
                            | OpKind::Immediate32to64
                            | OpKind::Immediate32
                    ) =>
            {
                Some(r0.number())
            }
            _ => None,
        }
    };
    let keep = const_add(i).filter(|&r| *avail >> r & 1 != 0);
    if keep.is_some() {
        c[7] += 1;
    }
    *avail |= bases;
    *avail &= !written | keep.map_or(0, |r| 1 << r);
    c
}

/// M1: per block, the planned bases (bit k for `plan[k]`) checked on every way into it: an instruction allowed to use
/// a base checks it at its first use; a write of the register and a call undo that. (The emission follows the same
/// steps; if it checks less, the flag of the base, which every write clears, sends the access the usual way.)
fn b_val_in(
    unit: &Unit,
    succ: &[Vec<usize>],
    root: usize,
    is_terminal: &dyn Fn(&Instruction) -> bool,
    plan: &[(usize, i64, i64, bool)],
    allow: &std::collections::HashMap<u64, u8>,
) -> Vec<u8> {
    use iced_x86::OpAccess;
    let n = succ.len();
    let mut preds = vec![Vec::new(); n];
    for (x, s) in succ.iter().enumerate() {
        for &y in s {
            if y < n {
                preds[y].push(x);
            }
        }
    }
    let mut f = iced_x86::InstructionInfoFactory::new();
    let step = |i: &Instruction, v: &mut u8, f: &mut iced_x86::InstructionInfoFactory| {
        if matches!(
            i.flow_control(),
            FlowControl::Call | FlowControl::IndirectCall
        ) {
            *v = 0;
            return;
        }
        if !i.is_string_instruction() {
            *v |= allow.get(&i.ip()).copied().unwrap_or(0);
        }
        let info = f.info(i);
        for u in info.used_registers() {
            if u.register().is_gpr()
                && !matches!(
                    u.access(),
                    OpAccess::Read | OpAccess::CondRead | OpAccess::NoMemAccess | OpAccess::None
                )
            {
                let r = u.register().full_register().number();
                if let Some(k) = plan.iter().position(|p| p.0 == r) {
                    *v &= !(1 << k);
                }
            }
        }
    };
    let mut inn = vec![u8::MAX; n];
    let mut out = vec![u8::MAX; n];
    inn[root] = 0;
    out[root] = 0;
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 50 {
        changed = false;
        rounds += 1;
        for x in 0..root {
            let mut a = if preds[x].is_empty() { 0 } else { u8::MAX };
            for &p in &preds[x] {
                a &= out[p];
            }
            let mut o = a;
            for i in unit.blocks[x].insns.iter().take_while(|i| !is_terminal(i)) {
                step(i, &mut o, &mut f);
            }
            if a != inn[x] || o != out[x] {
                inn[x] = a;
                out[x] = o;
                changed = true;
            }
        }
    }
    inn
}

/// The M1 count's analysis: per block (and the head), the base registers checked on every way into it.
fn m1_avail_in(
    unit: &Unit,
    succ: &[Vec<usize>],
    root: usize,
    is_terminal: &dyn Fn(&Instruction) -> bool,
) -> Vec<u16> {
    let n = succ.len();
    let mut preds = vec![Vec::new(); n];
    for (x, s) in succ.iter().enumerate() {
        for &y in s {
            if y < n {
                preds[y].push(x);
            }
        }
    }
    let mut f = iced_x86::InstructionInfoFactory::new();
    let mut inn = vec![u16::MAX; n];
    let mut out = vec![u16::MAX; n];
    inn[root] = 0;
    out[root] = 0;
    // (an entry is also reached from the head: the dispatcher or another unit; nothing is known there)
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 50 {
        changed = false;
        rounds += 1;
        for x in 0..root {
            let mut a = if preds[x].is_empty() { 0 } else { u16::MAX };
            for &p in &preds[x] {
                a &= out[p];
            }
            let mut o = a;
            for i in unit.blocks[x].insns.iter().take_while(|i| !is_terminal(i)) {
                m1_step(i, &mut o, &mut f);
            }
            if a != inn[x] || o != out[x] {
                inn[x] = a;
                out[x] = o;
                changed = true;
            }
        }
    }
    inn
}

/// COUNT (2026-11-24): merge blocks emitted with the kind of the flags record known
pub static MERGE_KNOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The bit of the flags record in the masks of valid and dirty locals.
const FLAGS: u32 = 1 << 16;
const ALL: u32 = 0x1ffff;

// imported functions (after them comes the unit's own function)
const F_LOAD: u32 = 0;
const F_STORE: u32 = 1;
const F_LOAD128: u32 = 2;
const F_STORE128: u32 = 3;
const F_FLAGS: u32 = 4;
const F_DIV: u32 = 5;
// (6, "mulhi": the high half of a product is computed inline, form F2)
const F_SLOT: u32 = 7;
const F_VOP: u32 = 8;
const F_FOP: u32 = 9;
const F_CAS: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TV {
    C(u64),
    L(u32),
    /// an address of the unit's code as it was when translated: where the code is now is this plus the delta
    A(u64),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TB {
    C(bool),
    L(u32),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TX_(u32);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// the block around the whole body: leaving the unit branches to its end
    Exit,
    /// a block whose end is an exit that writes exactly these locals to the context block: shared by the places
    /// inside it that leave the unit with this set of written locals
    Shared(u32),
    Loop(usize),
    /// a block whose end is where this block of the unit starts
    Followed(usize),
    /// control flow inside one instruction, or the arm of a conditional branch
    Inner,
}

/// The most bytes of code a unit's translation may come to (V8 compiles no function of more than 7,654,321 bytes;
/// a body of more than 7,000,000 is refused by the engine).
const OVER: usize = 7_500_000;
/// DIAGNOSTIC (2026-11-23): the store of a locked instruction always goes to the runtime.
const NO_INLINE_CAS: bool = false;

pub struct Emitter<'a> {
    /// The code has grown past `OVER`: nothing more is written, and the translation is given up (the unit stays
    /// with the first stage). (2026-11-23: there was no bound while a unit was translated. In the Node workload the
    /// code of one unit grew until the VM's heap was used up, inside `flags_inline`, 22 s into the first run.)
    over: bool,
    /// TRIAL E2: the table index of slot 0; the kinds of glue function this unit calls, in the order of their types
    tbase: u32,
    glue_types: Vec<u32>,
    /// TRIAL L1: the places in `code` of the bytes that name a local
    local_at: Vec<u32>,
    /// TRIAL E2: the frames (by their place in `frames`) of shared exits that some exit branches to
    shared_used: Vec<usize>,
    code: Vec<u8>,
    /// bytes of code by what they are for (`CATS`), the category being emitted, and where its bytes start
    cat_bytes: [u64; CATS.len()],
    /// DIAGNOSTIC (`COVER`): where the unit's marks are (one byte a block, set when the block runs); 0: none
    cover: u64,
    cat: usize,
    cat_mark: usize,
    /// the category of the register loads and stores being emitted
    state_cat: usize,
    /// branch hints: (offset in `code` of an `if`, 1 = likely taken, 0 = unlikely)
    hints: Vec<(u32, u8)>,
    /// offset, in the vCPU's block, of the table of remembered translations for this unit's privilege level
    tlb: u64,
    /// form A1: where the vCPU's block is in linear memory, written into the code as a constant while the engine has
    /// one vCPU (such code is that vCPU's alone); 0 = through the local, the same code for every vCPU
    cbase: u64,
    /// form A1: whether the code being emitted reaches the block through the constant (not in the first check
    /// of the prologue, which the threads that compile ahead run with a block of their own)
    konst: bool,
    /// what is known, where code is being emitted, about the flags record in the locals: its kind and size
    known: Option<(FlagKind, u32)>,
    /// Which locals hold the current value (bits 0..15: the general registers; `FLAGS`: the flags record), and
    /// which of those are newer than the context block. A register is loaded from the context when it is first
    /// used, and written back only if it was written.
    valid: u32,
    dirty: u32,
    /// `dirty` at the start of the instruction being translated
    start_dirty: u32,
    /// registers the instruction used (or wrote) inside one of its conditional parts without their being loaded
    /// (or marked as written) before the instruction: it is translated again with that done first
    redo_use: u32,
    redo_def: u32,
    frames: Vec<Frame>,
    n64: u32,
    n32: u32,
    nx: u32,
    /// the instruction being translated does something this engine does not translate
    unsupported: bool,
    /// depth of conditional parts (if_then, rep_loop) of the instruction being translated
    conditional: u32,
    /// the instruction being translated is locked (LOCK prefix, XCHG with memory): the frame of its retry loop,
    /// and (address, size, value) of what it read, once it has read
    locked: Option<(usize, Option<(TV, u32, TV)>)>,
    is_locked: bool,
    /// the load-for-write of the instruction being translated: (address, size, local of the entry, local that
    /// is 1 if the entry covered it)
    last_w: Option<(TV, u32, u32, u32)>,
    cur_ip: u64,
    /// TRIAL form X1: the local holding the tag the last check read
    miss_tag: Option<u32>,
    /// TRIAL: per instruction address, rsp minus the function's rsp at its entry (None: the unit is not planned)
    sp_plan: Option<std::collections::HashMap<u64, i64>>,
    /// form M3: the edges (from block, to address) that arrive at another depth of the stack than planned
    sp_off: std::collections::HashSet<(usize, u64)>,
    /// the offsets (from the function's rsp at entry) the activation's one check covers
    sp_lo: i64,
    sp_hi: i64,
    /// rsp's offset where code is being emitted
    sp_cur: Option<i64>,
    /// temporaries that are rsp-at-entry plus a known offset
    sp_prov: Vec<(u32, i64)>,
    /// TRIAL: the planned base registers: (register, lowest offset, end of the highest access, validated for writing)
    b_plan: Vec<(usize, i64, i64, bool)>,
    /// temporaries that are the current value of planned register k plus a known offset
    b_prov: Vec<(u32, usize, i64)>,
    /// not for this instruction (string instructions change their registers as they go)
    b_off: bool,
    /// per instruction address: the planned registers (bit k) whose check pays here (enough uses of the register
    /// plus a constant, in this block, before it is written again)
    b_allow: std::collections::HashMap<u64, u8>,
    /// the planned registers whose check is up to date where code is being emitted
    b_val: u8,
    b_now: u8,
    b_saved: u8,
    b_ip: u64,
    has_store: bool,
    slot_for: &'a mut dyn FnMut(u64) -> Option<(u32, u64)>,
    /// the index of an operation in the runtime's list
    op_index: &'a mut dyn FnMut(Op) -> u32,
    pub calls: u32,
    pub interp_exits: u32,
}

fn ma(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        memory_index: 0,
    }
}

impl<'a> Emitter<'a> {
    fn e(&mut self, i: W) {
        if self.code.len() > OVER {
            self.over = true;
            return;
        }
        // TRIAL L1: where the code names a local (one byte each: there are fewer than 128 of them)
        let local = matches!(i, W::LocalGet(_) | W::LocalSet(_) | W::LocalTee(_));
        i.encode(&mut self.code);
        if local {
            self.local_at.push(self.code.len() as u32 - 1);
        }
    }
    /// The bytes from here on are for category `c`; returns the category to go back to with `cat_end`.
    fn cat_begin(&mut self, c: usize) -> usize {
        self.cat_bytes[self.cat] += (self.code.len() - self.cat_mark) as u64;
        self.cat_mark = self.code.len();
        std::mem::replace(&mut self.cat, c)
    }
    fn cat_end(&mut self, back: usize) {
        self.cat_begin(back);
    }
    fn t64(&mut self) -> u32 {
        if self.n64 >= N64 {
            self.unsupported = true;
            return T64;
        }
        self.n64 += 1;
        T64 + self.n64 - 1
    }
    fn t32(&mut self) -> u32 {
        if self.n32 >= N32 {
            self.unsupported = true;
            return T32;
        }
        self.n32 += 1;
        T32 + self.n32 - 1
    }
    fn tx(&mut self) -> u32 {
        if self.nx >= NX {
            self.unsupported = true;
            return TX;
        }
        self.nx += 1;
        TX + self.nx - 1
    }
    fn push(&mut self, v: TV) {
        match v {
            TV::C(c) => self.e(W::I64Const(c as i64)),
            TV::L(l) => self.e(W::LocalGet(l)),
            TV::A(a) => {
                self.e(W::I64Const(a as i64));
                self.e(W::LocalGet(L_DELTA));
                self.e(W::I64Add);
            }
        }
    }
    fn push_b(&mut self, b: TB) {
        match b {
            TB::C(c) => self.e(W::I32Const(c as i32)),
            TB::L(l) => self.e(W::LocalGet(l)),
        }
    }
    /// pop an i64 into a fresh temporary
    fn set64(&mut self) -> TV {
        let t = self.t64();
        self.e(W::LocalSet(t));
        TV::L(t)
    }
    fn set32(&mut self) -> TB {
        let t = self.t32();
        self.e(W::LocalSet(t));
        TB::L(t)
    }
    fn ctx_addr(&mut self) {
        if self.konst {
            self.e(W::I32Const(self.cbase as i32));
        } else {
            self.e(W::LocalGet(L_CTX));
        }
    }
    /// TRIAL form A1: add the block's place to the i32 offset on the stack, unless it is a constant: then it is
    /// returned, to go into the offsets of the accesses through that value
    fn ctx_plus(&mut self) -> u64 {
        if self.konst {
            self.cbase
        } else {
            self.e(W::LocalGet(L_CTX));
            self.e(W::I32Add);
            0
        }
    }
    /// TRIAL form A1: the block's place, if it is in the offsets of accesses through a value from `ctx_plus`
    fn cb(&self) -> u64 {
        if self.konst { self.cbase } else { 0 }
    }
    fn ctx_load64(&mut self, off: u64) {
        self.ctx_addr();
        self.e(W::I64Load(ma(off, 3)));
    }
    fn ctx_load32(&mut self, off: u64) {
        self.ctx_addr();
        self.e(W::I32Load(ma(off, 2)));
    }
    /// branch depth of the frame at index `k`
    fn depth_of(&self, k: usize) -> u32 {
        (self.frames.len() - 1 - k) as u32
    }
    fn open(&mut self, what: W<'static>, f: Frame) {
        self.e(what);
        self.frames.push(f);
    }
    /// An `if` whose condition is almost always true (`likely`) or almost never: the engine that compiles the code
    /// keeps the other arm out of the way, and keeps what only that arm needs out of the common path.
    fn open_if(&mut self, likely: bool) {
        self.hints.push((self.code.len() as u32, likely as u8));
        self.open(W::If(BlockType::Empty), Frame::Inner);
    }
    fn close(&mut self) {
        self.e(W::End);
        self.frames.pop();
    }

    /// Leave the unit: the dispatcher (or the calling unit) continues at `rip`.
    fn exit(&mut self, rip: TV, status: u32, reason: u32) {
        let back = self.cat_begin(3);
        let r = self.exit_inner(rip, status, reason);
        self.cat_end(back);
        r
    }
    fn exit_inner(&mut self, rip: TV, status: u32, reason: u32) {
        // (Measured: one shared epilogue for the rare exits, writing the locals named by a mask, made the code a
        // quarter smaller and the Python workload 2.5 s slower: every register's local is then live at every such
        // exit. Each exit writes what is dirty where it is.)
        if let Some(k) = self
            .frames
            .iter()
            .rposition(|f| *f == Frame::Shared(self.dirty))
        {
            self.shared_used.push(k);
            self.push(rip);
            self.e(W::LocalSet(L_RIP));
            self.e(W::I32Const(status as i32));
            self.e(W::LocalSet(L_STATUS));
            self.e(W::I32Const(reason as i32));
            self.e(W::LocalSet(L_WHY));
            self.e(W::Br(self.depth_of(k)));
            return;
        }
        self.state_cat = 8;
        self.store_bits(self.dirty);
        self.state_cat = 2;
        self.ctx_addr();
        self.e(W::I32Const(reason as i32));
        self.e(W::I32Store(ma(ctx::WHY, 2)));
        self.push(rip);
        self.e(W::LocalSet(L_RIP));
        self.e(W::I32Const(status as i32));
        self.e(W::LocalSet(L_STATUS));
        let k = self
            .frames
            .iter()
            .position(|f| *f == Frame::Exit)
            .expect("exit frame");
        self.e(W::Br(self.depth_of(k)));
    }
    /// TRIAL E2. The inline check of a load or a store missed, and the callee's own arguments are on the stack:
    /// pass along what is not yet in the context block (which registers, the flags record) and where the instruction
    /// is, and call the glue function for that many values. If the access raises an exception, the glue writes
    /// those values to the context block and throws: nothing here checks for it, and no exit is emitted. A store
    /// that would change translated code is not made: the glue throws in the same way, and the reference runs
    /// the instruction.
    /// False: more registers are unwritten than the glue takes (nothing was emitted).
    fn glue_call(&mut self, store: bool) -> bool {
        // TRIAL form X1: the tag read by the check, used here (a word nobody reads) so that V8 reads it once
        if let Some(t) = self.miss_tag.take() {
            self.ctx_addr();
            self.e(W::LocalGet(t));
            self.e(W::I64Store(ma(1016, 3)));
        }
        let regs = self.dirty & 0xffff;
        let n = regs.count_ones();
        if n > GLUE_REGS {
            E2_SITES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        E2_SITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let flags = self.dirty & FLAGS != 0;
        let back = self.cat_begin(3);
        self.e(W::I32Const(regs as i32));
        self.push(TV::A(self.cur_ip));
        if flags {
            for l in [L_FK, L_FSZ, L_FA, L_FB, L_FR, L_FX] {
                self.e(W::LocalGet(l));
            }
        }
        for r in 0..16 {
            if regs & (1 << r) != 0 {
                self.e(W::LocalGet(L_GPR + r));
            }
        }
        let kind = glue_kind(store, flags, n);
        // TRIAL S1: the index of a glue function's type is the same in every module (FIRST_GLUE_TYPE + its kind),
        // so that bodies emitted apart can be put into one module
        if !self.glue_types.contains(&kind) {
            self.glue_types.push(kind);
        }
        self.e(W::I32Const(
            (self.tbase as u64 + GLUE_BASE + 1 + kind as u64) as i32,
        ));
        self.e(W::CallIndirect {
            type_index: FIRST_GLUE_TYPE + kind,
            table_index: 0,
        });
        self.cat_end(back);
        true
    }
    /// After a runtime function that can raise an exception or notice a write to code.
    fn after_rt(&mut self) {
        let back = self.cat_begin(3);
        let r = self.after_rt_inner();
        self.cat_end(back);
        r
    }
    fn after_rt_inner(&mut self) {
        self.ctx_load32(ctx::EXC);
        self.e(W::LocalTee(L_E));
        self.open_if(false);
        self.e(W::LocalGet(L_E));
        self.e(W::I32Const(1));
        self.e(W::I32Eq);
        self.open(W::If(BlockType::Empty), Frame::Inner);
        // an exception: the dispatcher delivers it with the state before this instruction
        self.exit(TV::A(self.cur_ip), EXITED, why::EXCEPTION);
        self.close();
        // code was written: finish this instruction, then leave
        self.e(W::I32Const(1));
        self.e(W::LocalSet(L_LEAVE));
        self.ctx_addr();
        self.e(W::I32Const(0));
        self.e(W::I32Store(ma(ctx::EXC, 2)));
        self.close();
    }
    /// Load these locals from the context block.
    fn load_bits(&mut self, bits: u32) {
        let back = self.cat_begin(self.state_cat);
        let r = self.load_bits_inner(bits);
        self.cat_end(back);
        r
    }
    fn load_bits_inner(&mut self, bits: u32) {
        for r in 0..16u64 {
            if bits & (1 << r) != 0 {
                self.ctx_load64(ctx::GPR + 8 * r);
                self.e(W::LocalSet(L_GPR + r as u32));
            }
        }
        if bits & FLAGS != 0 {
            self.ctx_load32(ctx::FK);
            self.e(W::LocalSet(L_FK));
            self.ctx_load32(ctx::FSZ);
            self.e(W::LocalSet(L_FSZ));
            for (l, off) in [
                (L_FA, ctx::FA),
                (L_FB, ctx::FB),
                (L_FR, ctx::FR),
                (L_FX, ctx::FX),
            ] {
                self.ctx_load64(off);
                self.e(W::LocalSet(l));
            }
            self.known = None;
        }
        self.valid |= bits;
    }
    /// Write these locals to the context block.
    fn store_bits(&mut self, bits: u32) {
        let back = self.cat_begin(self.state_cat);
        let r = self.store_bits_inner(bits);
        self.cat_end(back);
        r
    }
    fn store_bits_inner(&mut self, bits: u32) {
        for r in 0..16u64 {
            if bits & (1 << r) != 0 {
                self.ctx_addr();
                self.e(W::LocalGet(L_GPR + r as u32));
                self.e(W::I64Store(ma(ctx::GPR + 8 * r, 3)));
            }
        }
        if bits & FLAGS != 0 {
            for (l, off) in [(L_FK, ctx::FK), (L_FSZ, ctx::FSZ)] {
                self.ctx_addr();
                self.e(W::LocalGet(l));
                self.e(W::I32Store(ma(off, 2)));
            }
            for (l, off) in [
                (L_FA, ctx::FA),
                (L_FB, ctx::FB),
                (L_FR, ctx::FR),
                (L_FX, ctx::FX),
            ] {
                self.ctx_addr();
                self.e(W::LocalGet(l));
                self.e(W::I64Store(ma(off, 3)));
            }
        }
    }
    /// The context block becomes current: what was written is stored.
    fn sync(&mut self) {
        self.state_cat = 7;
        self.store_bits(self.dirty);
        self.state_cat = 2;
        self.dirty = 0;
    }
    /// The locals in `bits` are about to be read.
    fn need(&mut self, bits: u32) {
        let missing = bits & !self.valid;
        if missing == 0 {
            return;
        }
        if self.conditional == 0 {
            self.load_bits(missing);
        } else {
            // a load here would run on one path only
            self.redo_use |= missing;
        }
    }
    /// The locals in `bits` are being written.
    fn def(&mut self, bits: u32) {
        if self.conditional > 0 {
            // an exit emitted earlier in this instruction (the head of a loop) must store the register too, and a
            // register written on one path only must have been loaded for the other
            self.redo_def |= bits & !self.start_dirty;
        }
        self.valid |= bits;
        self.dirty |= bits;
    }
    fn attention_check(&mut self, at: u64) {
        let back = self.cat_begin(3);
        let r = self.attention_check_inner(at);
        self.cat_end(back);
        r
    }
    fn attention_check_inner(&mut self, at: u64) {
        self.ctx_load32(ctx::ATTN);
        self.open_if(false);
        self.exit(TV::A(at), EXITED, why::ATTENTION);
        self.close();
    }
    /// The arithmetic flags of the recorded operation, as an i64 on the stack.
    fn flags_value(&mut self) {
        self.need(FLAGS);
        // TRIAL form F2: when the kind of the record is known here, the flags are computed here (as the runtime's
        // `materialize` does); before, every such read called the runtime (32 million calls a run: rotates, bit
        // tests and CLC/STC that keep the other flags, LAHF, conditions and carries the inline forms do not cover)
        if let Some((k, size)) = if self.conditional == 0 {
            self.known
        } else {
            None
        } {
            if matches!(size, 1 | 2 | 4 | 8) && self.flags_inline(k, size) {
                return;
            }
        }
        for l in [L_FK, L_FSZ, L_FA, L_FB, L_FR, L_FX] {
            self.e(W::LocalGet(l));
        }
        self.e(W::Call(F_FLAGS));
    }
    /// TRIAL form F2: `materialize` of a record of a kind known here, as an i64 on the stack. False: not this kind.
    fn flags_inline(&mut self, k: FlagKind, size: u32) -> bool {
        use crate::flags::{ARITH_FLAGS, CF, OF};
        let s = 1u64 << (size * 8 - 1);
        match k {
            FlagKind::Explicit => {
                self.e(W::LocalGet(L_FR));
                self.e(W::I64Const(ARITH_FLAGS as i64));
                self.e(W::I64And);
                return true;
            }
            FlagKind::Logic
            | FlagKind::Add
            | FlagKind::Sub
            | FlagKind::Inc
            | FlagKind::Dec
            | FlagKind::Mul => {}
            _ => return false,
        }
        // ZF, SF, PF of the result
        self.sized(L_FR, size, false);
        self.e(W::I64Eqz);
        self.e(W::I64ExtendI32U);
        self.e(W::I64Const(6));
        self.e(W::I64Shl);
        self.e(W::LocalGet(L_FR));
        self.e(W::I64Const(s as i64));
        self.e(W::I64And);
        self.e(W::I64Const(0));
        self.e(W::I64Ne);
        self.e(W::I64ExtendI32U);
        self.e(W::I64Const(7));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        self.e(W::LocalGet(L_FR));
        self.e(W::I64Const(0xff));
        self.e(W::I64And);
        self.e(W::I64Popcnt);
        self.e(W::I64Const(1));
        self.e(W::I64And);
        self.e(W::I64Const(1));
        self.e(W::I64Xor);
        self.e(W::I64Const(2));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        // (x ^ y) & (z ^ w) & sign, as the OF bit
        let of = |e: &mut Self, x: u32, y: u32, z: u32, w: u32| {
            e.e(W::LocalGet(x));
            e.e(W::LocalGet(y));
            e.e(W::I64Xor);
            e.e(W::LocalGet(z));
            e.e(W::LocalGet(w));
            e.e(W::I64Xor);
            e.e(W::I64And);
            e.e(W::I64Const(s as i64));
            e.e(W::I64And);
            e.e(W::I64Const(0));
            e.e(W::I64Ne);
            e.e(W::I64ExtendI32U);
            e.e(W::I64Const(11));
            e.e(W::I64Shl);
            e.e(W::I64Or);
        };
        let af = |e: &mut Self| {
            e.e(W::LocalGet(L_FA));
            e.e(W::LocalGet(L_FB));
            e.e(W::I64Xor);
            e.e(W::LocalGet(L_FR));
            e.e(W::I64Xor);
            e.e(W::I64Const(0x10));
            e.e(W::I64And);
            e.e(W::I64Or);
        };
        // (sized x == c) << shift
        let eq = |e: &mut Self, mask: u64, c: u64, shift: i64, full: bool| {
            if full {
                e.sized(L_FR, size, false);
            } else {
                e.e(W::LocalGet(L_FR));
                e.e(W::I64Const(mask as i64));
                e.e(W::I64And);
            }
            e.e(W::I64Const(c as i64));
            e.e(W::I64Eq);
            e.e(W::I64ExtendI32U);
            e.e(W::I64Const(shift));
            e.e(W::I64Shl);
            e.e(W::I64Or);
        };
        match k {
            FlagKind::Add | FlagKind::Sub => {
                let (x, y) = if k == FlagKind::Add {
                    (L_FR, L_FA)
                } else {
                    (L_FA, L_FB)
                };
                self.sized(x, size, false);
                self.sized(y, size, false);
                self.e(W::I64LtU);
                self.e(W::I64ExtendI32U);
                self.e(W::I64Or);
                if k == FlagKind::Add {
                    of(self, L_FA, L_FR, L_FB, L_FR);
                } else {
                    of(self, L_FA, L_FB, L_FA, L_FR);
                }
                af(self);
            }
            FlagKind::Inc | FlagKind::Dec => {
                self.e(W::LocalGet(L_FX));
                self.e(W::I64Const(CF as i64));
                self.e(W::I64And);
                self.e(W::I64Or);
                let inc = k == FlagKind::Inc;
                eq(self, 0, if inc { s } else { s - 1 }, 11, true);
                eq(self, 0xf, if inc { 0 } else { 0xf }, 4, false);
            }
            FlagKind::Mul => {
                self.e(W::LocalGet(L_FX));
                self.e(W::I64Const(1));
                self.e(W::I64And);
                self.e(W::I64Const((CF | OF) as i64));
                self.e(W::I64Mul);
                self.e(W::I64Or);
            }
            _ => {}
        }
        true
    }
    fn bit(&mut self, f: u32, bit: u64) {
        self.e(W::LocalGet(f));
        self.e(W::I64Const(bit as i64));
        self.e(W::I64And);
        self.e(W::I64Const(0));
        self.e(W::I64Ne);
    }
}

impl<'a> Emitter<'a> {
    /// Leaves on the stack whether the access of `size` bytes at `addr` is covered by a remembered translation
    /// (`write`: one that allows writing); the entry's offset is left in the returned local.
    fn tlb_hit(&mut self, addr: TV, size: u32, write: bool) -> u32 {
        self.count(696);
        let e = self.t32();
        // the page of the last byte: the entry's page only if the whole access is inside that page
        self.push(addr);
        if size > 1 {
            self.e(W::I64Const(size as i64 - 1));
            self.e(W::I64Add);
        }
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.push(addr);
        self.e(W::I32WrapI64);
        self.e(W::I32Const(12 - TLB_ENTRY_SHIFT as i32));
        self.e(W::I32ShrU);
        self.e(W::I32Const(((TLB_SIZE as i32) - 1) << TLB_ENTRY_SHIFT));
        self.e(W::I32And);
        let c = self.ctx_plus();
        self.e(W::LocalTee(e));
        self.e(W::I64Load(ma(c + self.tlb + if write { 8 } else { 0 }, 3)));
        // TRIAL form X1: the tag is kept in a local that the miss path uses too; a tag used only by the compare is
        // read twice by V8 (into a register, and again as the compare's memory operand: V-20)
        let tag = self.t64();
        self.e(W::LocalTee(tag));
        self.miss_tag = Some(tag);
        self.e(W::I64Eq);
        e
    }
    /// Where `addr` is in the guest's memory (memory 1, 64-bit: design/memory-ja.md 0.2), for the entry in local
    /// `e`: the address plus the page's difference.
    fn tlb_address(&mut self, addr: TV, e: u32) {
        self.push(addr);
        self.e(W::LocalGet(e));
        self.e(W::I64Load(ma(self.cb() + self.tlb + 16, 3)));
        self.e(W::I64Add);
    }
    /// TRIAL: the offset from the function's rsp at entry, if `v` is known to be that plus a constant.
    fn count(&mut self, off: u64) {
        if COUNT {
            self.e(W::LocalGet(L_CTX));
            self.e(W::LocalGet(L_CTX));
            self.e(W::I64Load(ma(off, 3)));
            self.e(W::I64Const(1));
            self.e(W::I64Add);
            self.e(W::I64Store(ma(off, 3)));
        }
    }
    /// form M3 (guard). The entry index in local `l` was read from the unit's table for a jump inside the unit; its
    /// top bit says that the entry was planned at another depth of the stack than the one the unit's indirect jumps
    /// leave with: then what the plan says about the stack no longer holds for this activation. The bit is taken off.
    fn off_plan(&mut self, l: u32) {
        self.e(W::LocalGet(l));
        self.e(W::I32Const(0));
        self.e(W::I32LtS);
        self.e(W::If(BlockType::Empty));
        self.count(736);
        self.e(W::I32Const(0));
        self.e(W::LocalSet(L_SOK));
        self.e(W::LocalGet(l));
        self.e(W::I32Const(0x7fff_ffff));
        self.e(W::I32And);
        self.e(W::LocalSet(l));
        self.e(W::End);
    }
    fn sp_of(&self, v: TV) -> Option<i64> {
        let TV::L(l) = v else { return None };
        self.sp_prov.iter().rev().find(|p| p.0 == l).map(|p| p.1)
    }
    fn b_of(&self, v: TV) -> Option<(usize, i64)> {
        let TV::L(l) = v else { return None };
        self.b_prov
            .iter()
            .rev()
            .find(|p| p.0 == l)
            .map(|p| (p.1, p.2))
    }
    /// TRIAL: the locals (whether, place minus address) under which the access can be made without a look-up.
    fn direct(&self, addr: TV, size: u32, store: bool) -> Option<(u32, u32, Option<i64>)> {
        if self.is_locked {
            return None;
        }
        if self
            .sp_of(addr)
            .is_some_and(|o| o >= self.sp_lo && o + size as i64 <= self.sp_hi)
        {
            return Some((L_SOK, L_SDELTA, None));
        }
        let (k, o) = self.b_of(addr)?;
        let p = self.b_plan[k];
        (o >= p.1 && o + size as i64 <= p.2 && (p.3 || !store)).then_some((
            L_ROK + 2 * k as u32,
            L_ROK + 2 * k as u32 + 1,
            Some(o),
        ))
    }
    /// Where a direct access is in the guest's memory: h + o for a planned base, else the address plus the difference.
    fn direct_address(&mut self, addr: TV, dl: u32, off: Option<i64>) {
        match off {
            Some(o) => {
                self.e(W::LocalGet(dl));
                if o != 0 {
                    self.e(W::I64Const(o));
                    self.e(W::I64Add);
                }
            }
            None => {
                self.push(addr);
                self.e(W::LocalGet(dl));
                self.e(W::I64Add);
            }
        }
    }
    /// TRIAL: the local of register `r` was just written: bring its check up to date, if it is a planned base.
    fn b_validate(&mut self, r: usize) {
        let Some(k) = self.b_plan.iter().position(|p| p.0 == r) else {
            return;
        };
        let (_, lo, hi, write) = self.b_plan[k];
        self.count(712);
        self.e(W::LocalGet(L_GPR + r as u32));
        self.e(W::I64Const(lo));
        self.e(W::I64Add);
        self.e(W::LocalTee(L_BA));
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::LocalGet(L_BA));
        self.e(W::I64Const(hi - lo - 1));
        self.e(W::I64Add);
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::I64Eq);
        self.e(W::LocalGet(L_BA));
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::LocalGet(L_BA));
        self.e(W::I32WrapI64);
        self.e(W::I32Const(12 - TLB_ENTRY_SHIFT as i32));
        self.e(W::I32ShrU);
        self.e(W::I32Const(((TLB_SIZE as i32) - 1) << TLB_ENTRY_SHIFT));
        self.e(W::I32And);
        let c = self.ctx_plus();
        self.e(W::LocalTee(L_BE));
        self.e(W::I64Load(ma(c + self.tlb + if write { 8 } else { 0 }, 3)));
        self.e(W::I64Eq);
        self.e(W::I32And);
        self.e(W::LocalSet(L_ROK + 2 * k as u32));
        // (M1: the place of the register's value, h = g + the page's difference; an access at g + o is at h + o,
        // with no use of g, while o is in the checked range)
        self.e(W::LocalGet(L_GPR + r as u32));
        self.e(W::LocalGet(L_BE));
        self.e(W::I64Load(ma(c + self.tlb + 16, 3)));
        self.e(W::I64Add);
        self.e(W::LocalSet(L_ROK + 2 * k as u32 + 1));
    }
    fn load_inline(&mut self, addr: TV, size: u32, for_write: bool) -> TV {
        let back = self.cat_begin(1);
        let r = self.load_inline_inner(addr, size, for_write);
        self.cat_end(back);
        r
    }
    fn load_inline_inner(&mut self, addr: TV, size: u32, for_write: bool) -> TV {
        if let Some((okl, dl, off)) = self.direct(addr, size, for_write) {
            let v = self.t64();
            self.e(W::LocalGet(okl));
            self.open_if(true);
            self.count(if okl == L_SOK { 656 } else { 704 });
            self.direct_address(addr, dl, off);
            self.e(match size {
                1 => W::I64Load8U(ga(0, 0)),
                2 => W::I64Load16U(ga(0, 0)),
                4 => W::I64Load32U(ga(0, 0)),
                _ => W::I64Load(ga(0, 0)),
            });
            self.e(W::LocalSet(v));
            self.e(W::Else);
            self.count(664);
            let prov = (
                std::mem::take(&mut self.sp_prov),
                std::mem::take(&mut self.b_prov),
            );
            let w = self.load_inline_inner(addr, size, for_write);
            (self.sp_prov, self.b_prov) = prov;
            self.push(w);
            self.e(W::LocalSet(v));
            self.close();
            return TV::L(v);
        }
        let v = self.t64();
        let ok = self.t32();
        let e = self.tlb_hit(addr, size, for_write);
        self.e(W::LocalTee(ok));
        if for_write && !self.is_locked {
            self.last_w = Some((addr, size, e, ok));
        }
        self.open_if(true);
        self.tlb_address(addr, e);
        self.e(match size {
            1 => W::I64Load8U(ga(0, 0)),
            2 => W::I64Load16U(ga(0, 0)),
            4 => W::I64Load32U(ga(0, 0)),
            _ => W::I64Load(ga(0, 0)),
        });
        self.e(W::LocalSet(v));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(
            (size | if for_write { 0x100 } else { 0 }) as i32,
        ));
        if self.glue_call(false) {
            self.e(W::LocalSet(v));
        } else {
            self.e(W::Call(F_LOAD));
            self.e(W::LocalSet(v));
            self.after_rt();
        }
        self.close();
        TV::L(v)
    }
    /// Push the low `size` bytes of a local, zero-extended (`signed`: sign-extended).
    fn sized(&mut self, l: u32, size: u32, signed: bool) {
        self.e(W::LocalGet(l));
        match (size, signed) {
            (8, _) => {}
            (4, false) => {
                self.e(W::I64Const(0xffff_ffff));
                self.e(W::I64And);
            }
            (2, false) => {
                self.e(W::I64Const(0xffff));
                self.e(W::I64And);
            }
            (_, false) => {
                self.e(W::I64Const(0xff));
                self.e(W::I64And);
            }
            (4, true) => self.e(W::I64Extend32S),
            (2, true) => self.e(W::I64Extend16S),
            (_, true) => self.e(W::I64Extend8S),
        }
    }
    /// A condition computed from the record in the locals, when its kind is known and the condition is simple.
    fn cond_inline(&mut self, cc: Cond) -> Option<TB> {
        let (k, size) = self.known?;
        if !matches!(size, 1 | 2 | 4 | 8) {
            return None;
        }
        let even = match (k, cc as u32 >> 1) {
            // ZF and SF come from the result for every recorded operation
            (FlagKind::Explicit, _) => return None,
            (_, 2) => {
                self.sized(L_FR, size, false);
                self.e(W::I64Eqz);
                true
            }
            (_, 4) => {
                self.sized(L_FR, size, true);
                self.e(W::I64Const(0));
                self.e(W::I64LtS);
                true
            }
            // a - b: the unsigned and signed orders of the operands
            (FlagKind::Sub, n @ (1 | 3 | 6 | 7)) => {
                let signed = n >= 6;
                self.sized(L_FA, size, signed);
                self.sized(L_FB, size, signed);
                self.e(match n {
                    1 => W::I64LtU,
                    3 => W::I64LeU,
                    6 => W::I64LtS,
                    _ => W::I64LeS,
                });
                true
            }
            // TRIAL form F2: a + b: CF (r < a), CF or ZF
            (FlagKind::Add, n @ (1 | 3)) => {
                self.sized(L_FR, size, false);
                self.sized(L_FA, size, false);
                self.e(W::I64LtU);
                if n == 3 {
                    self.sized(L_FR, size, false);
                    self.e(W::I64Eqz);
                    self.e(W::I32Or);
                }
                true
            }
            // and / or / xor / test: CF = OF = 0
            (FlagKind::Logic, 1) => {
                self.e(W::I32Const(0));
                true
            }
            (FlagKind::Logic, 3) => {
                self.sized(L_FR, size, false);
                self.e(W::I64Eqz);
                true
            }
            (FlagKind::Logic, 6) => {
                self.sized(L_FR, size, true);
                self.e(W::I64Const(0));
                self.e(W::I64LtS);
                true
            }
            (FlagKind::Logic, 7) => {
                self.sized(L_FR, size, true);
                self.e(W::I64Const(0));
                self.e(W::I64LeS);
                true
            }
            _ => false,
        };
        if !even {
            return None;
        }
        if cc as u32 & 1 != 0 {
            self.e(W::I32Eqz);
        }
        Some(self.set32())
    }

    /// The store of a locked instruction: only if the memory still holds what the instruction read; otherwise back
    /// to its load.
    fn locked_store(&mut self, addr: TV, size: u32, v: TV) {
        let Some((frame, Some((a, sz, old)))) = self.locked else {
            self.unsupported = true;
            return;
        };
        // (the state is as at the load: a second execution finds what the first did)
        if a != addr || sz != size || self.conditional != 0 || self.dirty != self.start_dirty {
            self.unsupported = true;
            return;
        }
        let back = self.cat_begin(1);
        self.has_store = true;
        let ok = self.t32();
        let e = self.tlb_hit(addr, size, true);
        // (the atomic instructions of wasm need an aligned address)
        self.push(addr);
        self.e(W::I32WrapI64);
        self.e(W::I32Const(size as i32 - 1));
        self.e(W::I32And);
        self.e(W::I32Eqz);
        self.e(W::I32And);
        if NO_INLINE_CAS {
            self.e(W::I32Const(0));
            self.e(W::I32And);
        }
        self.open_if(true);
        self.tlb_address(addr, e);
        self.push(old);
        self.push(v);
        self.e(match size {
            1 => W::I64AtomicRmw8CmpxchgU(ga(0, 0)),
            2 => W::I64AtomicRmw16CmpxchgU(ga(0, 1)),
            4 => W::I64AtomicRmw32CmpxchgU(ga(0, 2)),
            _ => W::I64AtomicRmwCmpxchg(ga(0, 3)),
        });
        self.push(old);
        self.e(W::I64Eq);
        self.e(W::LocalSet(ok));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(size as i32));
        self.push(old);
        self.push(v);
        self.e(W::Call(F_CAS));
        self.e(W::LocalSet(ok));
        self.after_rt();
        self.close();
        self.e(W::LocalGet(ok));
        self.e(W::I32Eqz);
        self.e(W::BrIf(self.depth_of(frame)));
        self.cat_end(back);
    }

    /// The bytes of `a` (0..16) and of `b` (16..32; zero if there is no `b`) chosen by `lanes`.
    fn shuffle(&mut self, a: TX_, b: Option<TX_>, lanes: [u8; 16]) -> TX_ {
        self.e(W::LocalGet(a.0));
        match b {
            Some(b) => self.e(W::LocalGet(b.0)),
            None => self.e(W::V128Const(0)),
        }
        self.e(W::I8x16Shuffle(lanes));
        let t = self.tx();
        self.e(W::LocalSet(t));
        TX_(t)
    }

    /// A vector operation done by the runtime on the scratch area.
    fn vector(&mut self, op: Op, a: TX_, b: Option<TX_>) -> TX_ {
        let k = (self.op_index)(op);
        self.ctx_addr();
        self.e(W::LocalGet(a.0));
        self.e(W::V128Store(ma(ctx::SCRATCH, 0)));
        if let Some(b) = b {
            self.ctx_addr();
            self.e(W::LocalGet(b.0));
            self.e(W::V128Store(ma(ctx::SCRATCH + 16, 0)));
        }
        self.e(W::I32Const(k as i32));
        self.e(W::Call(F_VOP));
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::SCRATCH, 0)));
        let t = self.tx();
        self.e(W::LocalSet(t));
        TX_(t)
    }
}

impl<'a> Ops for Emitter<'a> {
    type V = TV;
    type B = TB;
    type X = TX_;

    fn c(&mut self, v: u64) -> TV {
        TV::C(v)
    }
    fn code_addr(&mut self, a: u64) -> TV {
        TV::A(a)
    }
    fn gpr(&mut self, r: usize) -> TV {
        self.need(1 << r);
        // a copy: the register may be written before this value is used
        self.e(W::LocalGet(L_GPR + r as u32));
        let t = self.set64();
        if let (4, Some(o), TV::L(l)) = (r, self.sp_cur, t) {
            self.sp_prov.push((l, o));
        }
        if let (Some(k), false, TV::L(l)) =
            (self.b_plan.iter().position(|p| p.0 == r), self.b_off, t)
        {
            if self.b_now & (1 << k) != 0 && self.conditional == 0 {
                // the first use of the register as a base since it was written: its one check
                if self.b_val & (1 << k) == 0 {
                    self.b_validate(r);
                    self.b_val |= 1 << k;
                }
                self.b_prov.push((l, k, 0));
            }
        }
        t
    }
    fn set_gpr(&mut self, r: usize, v: TV) {
        if r == 4 {
            self.sp_cur = if self.conditional == 0 {
                self.sp_of(v)
            } else {
                None
            };
        }
        self.def(1 << r);
        self.push(v);
        self.e(W::LocalSet(L_GPR + r as u32));
        if let Some(k) = self.b_plan.iter().position(|p| p.0 == r) {
            self.b_prov.retain(|p| p.1 != k);
            self.b_val &= !(1 << k);
            // (M1: h is for the value it was made from; whatever the emission knows, the flag says so at run time)
            self.e(W::I32Const(0));
            self.e(W::LocalSet(L_ROK + 2 * k as u32));
        }
    }
    fn bin(&mut self, op: Bin, a: TV, b: TV) -> TV {
        if let (TV::C(x), TV::C(y)) = (a, b) {
            return TV::C(crate::exec::bin_eval(op, x, y));
        }
        self.push(a);
        self.push(b);
        match op {
            Bin::Add => self.e(W::I64Add),
            Bin::Sub => self.e(W::I64Sub),
            Bin::And => self.e(W::I64And),
            Bin::Or => self.e(W::I64Or),
            Bin::Xor => self.e(W::I64Xor),
            Bin::Shl => self.e(W::I64Shl),
            Bin::Shr => self.e(W::I64ShrU),
            Bin::Sar => self.e(W::I64ShrS),
            Bin::Mul => self.e(W::I64Mul),
            Bin::Rotl => self.e(W::I64Rotl),
            Bin::Rotr => self.e(W::I64Rotr),
            Bin::MulHiU | Bin::MulHiS => {
                // TRIAL form F2: the high half of the product from four 32 x 32 products (24 million runtime calls
                // a run before: IMUL of 8 bytes needs it for OF, MUL and IMUL of one operand for RDX)
                let (lb, la, t, u) = (self.t64(), self.t64(), self.t64(), self.t64());
                self.e(W::LocalSet(lb));
                self.e(W::LocalSet(la));
                let lo = |e: &mut Self, l: u32| {
                    e.e(W::LocalGet(l));
                    e.e(W::I64Const(0xffff_ffff));
                    e.e(W::I64And);
                };
                let hi = |e: &mut Self, l: u32| {
                    e.e(W::LocalGet(l));
                    e.e(W::I64Const(32));
                    e.e(W::I64ShrU);
                };
                lo(self, la);
                lo(self, lb);
                self.e(W::I64Mul);
                self.e(W::LocalSet(t));
                hi(self, la);
                lo(self, lb);
                self.e(W::I64Mul);
                hi(self, t);
                self.e(W::I64Add);
                self.e(W::LocalSet(u));
                lo(self, la);
                hi(self, lb);
                self.e(W::I64Mul);
                lo(self, u);
                self.e(W::I64Add);
                self.e(W::LocalSet(t));
                hi(self, la);
                hi(self, lb);
                self.e(W::I64Mul);
                hi(self, u);
                self.e(W::I64Add);
                hi(self, t);
                self.e(W::I64Add);
                if op == Bin::MulHiS {
                    for (x, y) in [(la, lb), (lb, la)] {
                        self.e(W::LocalGet(x));
                        self.e(W::I64Const(63));
                        self.e(W::I64ShrS);
                        self.e(W::LocalGet(y));
                        self.e(W::I64And);
                        self.e(W::I64Sub);
                    }
                }
            }
        }
        let t = self.set64();
        // (an address is formed as displacement + base: the constant comes first)
        let (a, b) = if let (Bin::Add, TV::C(_), TV::L(_)) = (op, a, b) {
            (b, a)
        } else {
            (a, b)
        };
        if let (Bin::Add | Bin::Sub, Some((k, o)), TV::C(c), TV::L(l)) = (op, self.b_of(a), b, t) {
            self.b_prov.push((
                l,
                k,
                if op == Bin::Add {
                    o.wrapping_add(c as i64)
                } else {
                    o.wrapping_sub(c as i64)
                },
            ));
        }
        if let (Bin::Add | Bin::Sub, Some(o), TV::C(c), TV::L(l)) = (op, self.sp_of(a), b, t) {
            self.sp_prov.push((
                l,
                if op == Bin::Add {
                    o.wrapping_add(c as i64)
                } else {
                    o.wrapping_sub(c as i64)
                },
            ));
        }
        t
    }
    fn un(&mut self, op: Un, a: TV) -> TV {
        if let TV::C(x) = a {
            return TV::C(crate::exec::un_eval(op, x));
        }
        match op {
            Un::Not => {
                self.push(a);
                self.e(W::I64Const(-1));
                self.e(W::I64Xor);
            }
            Un::Neg => {
                self.e(W::I64Const(0));
                self.push(a);
                self.e(W::I64Sub);
            }
            Un::Popcnt64 => {
                self.push(a);
                self.e(W::I64Popcnt);
            }
            Un::Ctz64 => {
                self.push(a);
                self.e(W::I64Ctz);
            }
            Un::Clz64 => {
                self.push(a);
                self.e(W::I64Clz);
            }
            Un::Bswap32 | Un::Bswap64 => {
                // byte by byte: sum of ((a >> 8k) & 0xff) << 8(n-1-k)
                let n = if op == Un::Bswap32 { 4 } else { 8 };
                self.e(W::I64Const(0));
                for k in 0..n {
                    self.push(a);
                    self.e(W::I64Const(8 * k));
                    self.e(W::I64ShrU);
                    self.e(W::I64Const(0xff));
                    self.e(W::I64And);
                    self.e(W::I64Const(8 * (n - 1 - k)));
                    self.e(W::I64Shl);
                    self.e(W::I64Or);
                }
            }
        }
        self.set64()
    }
    fn sext(&mut self, a: TV, bits: u32) -> TV {
        if let TV::C(x) = a {
            let sh = 64 - bits;
            return TV::C((((x << sh) as i64) >> sh) as u64);
        }
        self.push(a);
        match bits {
            8 => self.e(W::I64Extend8S),
            16 => self.e(W::I64Extend16S),
            32 => self.e(W::I64Extend32S),
            64 => {}
            _ => {
                self.e(W::I64Const(64 - bits as i64));
                self.e(W::I64Shl);
                self.e(W::I64Const(64 - bits as i64));
                self.e(W::I64ShrS);
            }
        }
        self.set64()
    }
    fn cmp(&mut self, op: Cmp, a: TV, b: TV) -> TB {
        if let (TV::C(x), TV::C(y)) = (a, b) {
            return TB::C(crate::exec::cmp_eval(op, x, y));
        }
        self.push(a);
        self.push(b);
        self.e(match op {
            Cmp::Eq => W::I64Eq,
            Cmp::Ne => W::I64Ne,
            Cmp::Ult => W::I64LtU,
            Cmp::Ule => W::I64LeU,
            Cmp::Slt => W::I64LtS,
            Cmp::Sle => W::I64LeS,
        });
        self.set32()
    }
    fn not_b(&mut self, c: TB) -> TB {
        if let TB::C(x) = c {
            return TB::C(!x);
        }
        self.push_b(c);
        self.e(W::I32Eqz);
        self.set32()
    }
    fn select(&mut self, c: TB, a: TV, b: TV) -> TV {
        if let TB::C(x) = c {
            return if x { a } else { b };
        }
        self.push(a);
        self.push(b);
        self.push_b(c);
        self.e(W::Select);
        self.set64()
    }
    fn b2v(&mut self, c: TB) -> TV {
        if let TB::C(x) = c {
            return TV::C(x as u64);
        }
        self.push_b(c);
        self.e(W::I64ExtendI32U);
        self.set64()
    }

    fn load(&mut self, addr: TV, size: u32) -> TV {
        self.load_inline(addr, size, false)
    }
    fn load_w(&mut self, addr: TV, size: u32) -> TV {
        if self.is_locked && self.locked.is_none() {
            // The instruction is executed again from here if another processor changes the memory before the store
            // (nothing of the guest's state is written between this load and the store).
            if self.conditional != 0 || self.dirty != self.start_dirty {
                self.unsupported = true;
            }
            self.open(W::Loop(BlockType::Empty), Frame::Inner);
            let frame = self.frames.len() - 1;
            let v = self.load_inline(addr, size, true);
            self.locked = Some((frame, Some((addr, size, v))));
            return v;
        }
        self.load_inline(addr, size, true)
    }
    fn store(&mut self, addr: TV, size: u32, v: TV) {
        if self.is_locked {
            return self.locked_store(addr, size, v);
        }
        let back = self.cat_begin(1);
        if let Some((okl, dl, off)) = self.direct(addr, size, true) {
            self.e(W::LocalGet(okl));
            self.open_if(true);
            self.count(if okl == L_SOK { 656 } else { 704 });
            self.direct_address(addr, dl, off);
            self.push(v);
            self.e(match size {
                1 => W::I64Store8(ga(0, 0)),
                2 => W::I64Store16(ga(0, 0)),
                4 => W::I64Store32(ga(0, 0)),
                _ => W::I64Store(ga(0, 0)),
            });
            self.e(W::Else);
            self.count(664);
            let prov = (
                std::mem::take(&mut self.sp_prov),
                std::mem::take(&mut self.b_prov),
            );
            self.last_w = None;
            self.store(addr, size, v);
            (self.sp_prov, self.b_prov) = prov;
            self.close();
            self.cat_end(back);
            return;
        }
        let e = match self.last_w {
            Some((a, sz, e, ok)) if a == addr && sz == size && self.conditional == 0 => {
                self.e(W::LocalGet(ok));
                e
            }
            _ => self.tlb_hit(addr, size, true),
        };
        self.open_if(true);
        self.tlb_address(addr, e);
        self.push(v);
        self.e(match size {
            1 => W::I64Store8(ga(0, 0)),
            2 => W::I64Store16(ga(0, 0)),
            4 => W::I64Store32(ga(0, 0)),
            _ => W::I64Store(ga(0, 0)),
        });
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(size as i32));
        self.push(v);
        if !self.glue_call(true) {
            // (only this store can find that code was written: a write through the table, or through the glue,
            // never changes translated code)
            self.has_store = true;
            self.e(W::Call(F_STORE));
            self.after_rt();
        }
        self.close();
        self.cat_end(back);
    }
    fn load128(&mut self, addr: TV) -> TX_ {
        let back = self.cat_begin(1);
        let t = self.tx();
        let e = self.tlb_hit(addr, 16, false);
        self.open_if(true);
        self.tlb_address(addr, e);
        self.e(W::V128Load(ga(0, 0)));
        self.e(W::LocalSet(t));
        self.e(W::Else);
        self.push(addr);
        self.e(W::Call(F_LOAD128));
        self.after_rt();
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::SCRATCH, 0)));
        self.e(W::LocalSet(t));
        self.close();
        self.cat_end(back);
        TX_(t)
    }
    fn store128(&mut self, addr: TV, v: TX_) {
        let back = self.cat_begin(1);
        self.has_store = true;
        let e = self.tlb_hit(addr, 16, true);
        self.open_if(true);
        self.tlb_address(addr, e);
        self.e(W::LocalGet(v.0));
        self.e(W::V128Store(ga(0, 0)));
        self.e(W::Else);
        self.ctx_addr();
        self.e(W::LocalGet(v.0));
        self.e(W::V128Store(ma(ctx::SCRATCH, 0)));
        self.push(addr);
        self.e(W::Call(F_STORE128));
        self.after_rt();
        self.close();
        self.cat_end(back);
    }
    fn fs_base(&mut self) -> TV {
        self.ctx_load64(ctx::FS_BASE);
        self.set64()
    }
    fn gs_base(&mut self) -> TV {
        self.ctx_load64(ctx::GS_BASE);
        self.set64()
    }

    fn set_flags(&mut self, k: FlagKind, size: u32, a: TV, b: TV, r: TV, extra: TV) {
        let back = self.cat_begin(4);
        self.def(FLAGS);
        // (inside a conditional part of an instruction the record may or may not be this one afterwards)
        self.known = if self.conditional == 0 {
            Some((k, size))
        } else {
            None
        };
        self.e(W::I32Const(k as i32));
        self.e(W::LocalSet(L_FK));
        self.e(W::I32Const(size as i32));
        self.e(W::LocalSet(L_FSZ));
        for (v, l) in [(a, L_FA), (b, L_FB), (r, L_FR), (extra, L_FX)] {
            self.push(v);
            self.e(W::LocalSet(l));
        }
        self.cat_end(back);
    }
    fn cond(&mut self, cc: Cond) -> TB {
        self.need(FLAGS);
        if let Some(b) = self.cond_inline(cc) {
            return b;
        }
        self.flags_value();
        let f = self.t64();
        self.e(W::LocalSet(f));
        use rflags::{CF, OF, PF, SF, ZF};
        // the condition of the even code; the odd code is its negation
        match cc as u32 >> 1 {
            0 => self.bit(f, OF),
            1 => self.bit(f, CF),
            2 => self.bit(f, ZF),
            3 => self.bit(f, CF | ZF),
            4 => self.bit(f, SF),
            5 => self.bit(f, PF),
            n => {
                // SF != OF
                self.e(W::LocalGet(f));
                self.e(W::I64Const(7));
                self.e(W::I64ShrU);
                self.e(W::LocalGet(f));
                self.e(W::I64Const(11));
                self.e(W::I64ShrU);
                self.e(W::I64Xor);
                self.e(W::I64Const(1));
                self.e(W::I64And);
                self.e(W::I32WrapI64);
                if n == 7 {
                    self.bit(f, ZF);
                    self.e(W::I32Or);
                }
            }
        }
        if cc as u32 & 1 != 0 {
            self.e(W::I32Eqz);
        }
        self.set32()
    }
    fn carry(&mut self) -> TV {
        // The carry of the commonest records is computed here: of a comparison or a subtraction (a < b), an
        // addition (r < a), a test (0), an increment or decrement (the carry they kept); of 8 or 4 bytes. Which
        // record it is, is looked at when the code runs if it is not known now. Other records go to the runtime.
        // (INC and DEC keep the carry, so each of them asks for it: measured in Go's compiler at 16 processors,
        // the runtime's computation of flags was 11% of the processors' time.)
        self.need(FLAGS);
        let res = self.t64();
        let known = if self.conditional == 0 {
            self.known
        } else {
            None
        };
        let mut open = 0;
        let cases: &[(u32, u32)] = &[
            (FlagKind::Inc as u32, 0),
            (FlagKind::Dec as u32, 0),
            (FlagKind::Sub as u32, 8),
            (FlagKind::Sub as u32, 4),
            (FlagKind::Add as u32, 8),
            (FlagKind::Add as u32, 4),
            (FlagKind::Logic as u32, 0),
        ];
        let mut done = false;
        for &(k, size) in cases {
            match known {
                Some((kk, sz)) => {
                    // (TRIAL form F2: an addition or subtraction of 1 or 2 bytes too, when it is known here)
                    let any = (k == FlagKind::Add as u32 || k == FlagKind::Sub as u32)
                        && size == 8
                        && matches!(sz, 1 | 2 | 4 | 8);
                    if kk as u32 != k || (size != 0 && sz != size && !any) {
                        continue;
                    }
                }
                None => {
                    self.e(W::LocalGet(L_FK));
                    self.e(W::I32Const(k as i32));
                    self.e(W::I32Eq);
                    if size != 0 {
                        self.e(W::LocalGet(L_FSZ));
                        self.e(W::I32Const(size as i32));
                        self.e(W::I32Eq);
                        self.e(W::I32And);
                    }
                    self.open(W::If(BlockType::Empty), Frame::Inner);
                }
            }
            if k == FlagKind::Inc as u32 || k == FlagKind::Dec as u32 {
                self.e(W::LocalGet(L_FX));
                self.e(W::I64Const(1));
                self.e(W::I64And);
            } else if k == FlagKind::Logic as u32 {
                self.e(W::I64Const(0));
            } else {
                let (x, y) = if k == FlagKind::Sub as u32 {
                    (L_FA, L_FB)
                } else {
                    (L_FR, L_FA)
                };
                let size = known.map_or(size, |(_, sz)| sz);
                self.sized(x, size, false);
                self.sized(y, size, false);
                self.e(W::I64LtU);
                self.e(W::I64ExtendI32U);
            }
            self.e(W::LocalSet(res));
            if known.is_some() {
                done = true;
                break;
            }
            self.e(W::Else);
            open += 1;
        }
        if !done {
            self.flags_value();
            self.e(W::I64Const(1));
            self.e(W::I64And);
            self.e(W::LocalSet(res));
        }
        for _ in 0..open {
            self.close();
        }
        TV::L(res)
    }
    fn flags(&mut self) -> TV {
        self.flags_value();
        self.set64()
    }
    fn df(&mut self) -> TV {
        self.ctx_load64(ctx::RFLAGS_OTHER);
        self.e(W::I64Const(10));
        self.e(W::I64ShrU);
        self.e(W::I64Const(1));
        self.e(W::I64And);
        self.set64()
    }
    fn set_df(&mut self, v: bool) {
        self.ctx_addr();
        self.ctx_load64(ctx::RFLAGS_OTHER);
        if v {
            self.e(W::I64Const(rflags::DF as i64));
            self.e(W::I64Or);
        } else {
            self.e(W::I64Const(!rflags::DF as i64));
            self.e(W::I64And);
        }
        self.e(W::I64Store(ma(ctx::RFLAGS_OTHER, 3)));
    }
    fn rflags(&mut self) -> TV {
        self.flags_value();
        self.ctx_load64(ctx::RFLAGS_OTHER);
        self.e(W::I64Or);
        self.set64()
    }
    fn set_rflags(&mut self, _v: TV) {
        // the instructions that write all of RFLAGS are run by the reference
        self.unsupported = true;
    }

    fn xmm(&mut self, r: usize) -> TX_ {
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::XMM + 16 * r as u64, 0)));
        let t = self.tx();
        self.e(W::LocalSet(t));
        TX_(t)
    }
    fn set_xmm(&mut self, r: usize, v: TX_) {
        self.ctx_addr();
        self.e(W::LocalGet(v.0));
        self.e(W::V128Store(ma(ctx::XMM + 16 * r as u64, 0)));
    }
    fn x_from(&mut self, lo: TV, hi: TV) -> TX_ {
        self.push(lo);
        self.e(W::I64x2Splat);
        self.push(hi);
        self.e(W::I64x2ReplaceLane(1));
        let t = self.tx();
        self.e(W::LocalSet(t));
        TX_(t)
    }
    fn x_lo(&mut self, x: TX_) -> TV {
        self.e(W::LocalGet(x.0));
        self.e(W::I64x2ExtractLane(0));
        self.set64()
    }
    fn x_hi(&mut self, x: TX_) -> TV {
        self.e(W::LocalGet(x.0));
        self.e(W::I64x2ExtractLane(1));
        self.set64()
    }
    fn vop(&mut self, op: VOp, a: TX_, b: TX_) -> TX_ {
        // the integer operations wasm has with the same meaning
        let direct = match op {
            VOp::And => Some(W::V128And),
            VOp::Or => Some(W::V128Or),
            VOp::Xor => Some(W::V128Xor),
            VOp::Add8 => Some(W::I8x16Add),
            VOp::Add16 => Some(W::I16x8Add),
            VOp::Add32 => Some(W::I32x4Add),
            VOp::Add64 => Some(W::I64x2Add),
            VOp::Sub8 => Some(W::I8x16Sub),
            VOp::Sub16 => Some(W::I16x8Sub),
            VOp::Sub32 => Some(W::I32x4Sub),
            VOp::Sub64 => Some(W::I64x2Sub),
            VOp::Eq8 => Some(W::I8x16Eq),
            VOp::Eq16 => Some(W::I16x8Eq),
            VOp::Eq32 => Some(W::I32x4Eq),
            VOp::Gt8S => Some(W::I8x16GtS),
            VOp::Gt16S => Some(W::I16x8GtS),
            VOp::Gt32S => Some(W::I32x4GtS),
            VOp::MinU8 => Some(W::I8x16MinU),
            VOp::MaxU8 => Some(W::I8x16MaxU),
            _ => None,
        };
        if let Some(w) = direct {
            self.e(W::LocalGet(a.0));
            self.e(W::LocalGet(b.0));
            self.e(w);
            let t = self.tx();
            self.e(W::LocalSet(t));
            return TX_(t);
        }
        // interleaving the low or high halves: a choice of bytes from the two operands
        let unpack = match op {
            VOp::UnpackLo8 => Some((1, 0)),
            VOp::UnpackLo16 => Some((2, 0)),
            VOp::UnpackLo32 => Some((4, 0)),
            VOp::UnpackLo64 => Some((8, 0)),
            VOp::UnpackHi8 => Some((1, 8)),
            VOp::UnpackHi16 => Some((2, 8)),
            VOp::UnpackHi32 => Some((4, 8)),
            VOp::UnpackHi64 => Some((8, 8)),
            _ => None,
        };
        if let Some((e, half)) = unpack {
            let mut lanes = [0u8; 16];
            for k in 0..8 / e {
                for j in 0..e {
                    lanes[2 * k * e + j] = (half + k * e + j) as u8;
                    lanes[2 * k * e + e + j] = (16 + half + k * e + j) as u8;
                }
            }
            return self.shuffle(a, Some(b), lanes);
        }
        if op == VOp::AndNot {
            // !a & b
            self.e(W::LocalGet(b.0));
            self.e(W::LocalGet(a.0));
            self.e(W::V128AndNot);
            let t = self.tx();
            self.e(W::LocalSet(t));
            return TX_(t);
        }
        self.vector(Op::V(op), a, Some(b))
    }
    fn vimm(&mut self, op: VImm, a: TX_, imm: u8) -> TX_ {
        // a choice of bytes of the operand (16..: zero)
        let pick: Option<[u8; 16]> = match op {
            VImm::Shuf32 => Some(std::array::from_fn(|i| {
                4 * ((imm >> (2 * (i / 4))) & 3) + (i % 4) as u8
            })),
            VImm::ShufLo16 => Some(std::array::from_fn(|i| {
                if i < 8 {
                    2 * ((imm >> (2 * (i / 2))) & 3) + (i % 2) as u8
                } else {
                    i as u8
                }
            })),
            VImm::ShufHi16 => Some(std::array::from_fn(|i| {
                if i < 8 {
                    i as u8
                } else {
                    8 + 2 * ((imm >> (2 * ((i - 8) / 2))) & 3) + (i % 2) as u8
                }
            })),
            VImm::ShrBytes => Some(std::array::from_fn(|i| {
                if i + imm.min(16) as usize >= 16 {
                    16
                } else {
                    i as u8 + imm
                }
            })),
            VImm::ShlBytes => Some(std::array::from_fn(|i| {
                if i < imm.min(16) as usize {
                    16
                } else {
                    i as u8 - imm
                }
            })),
            #[allow(unreachable_patterns)]
            _ => None,
        };
        if let Some(lanes) = pick {
            return self.shuffle(a, None, lanes);
        }
        // shifts of every lane by a constant (a count of the lane's width or more gives zero, or all sign bits)
        let c = imm as u32;
        let (bits, arithmetic) = match op {
            VImm::Shl16 | VImm::Shr16 => (16, false),
            VImm::Shl32 | VImm::Shr32 => (32, false),
            VImm::Shl64 | VImm::Shr64 => (64, false),
            VImm::Sar16 => (16, true),
            VImm::Sar32 => (32, true),
            _ => return self.vector(Op::I(op, imm), a, None),
        };
        let t = self.tx();
        if c >= bits && !arithmetic {
            self.e(W::V128Const(0));
        } else {
            self.e(W::LocalGet(a.0));
            self.e(W::I32Const(c.min(bits - 1) as i32));
            self.e(match op {
                VImm::Shl16 => W::I16x8Shl,
                VImm::Shl32 => W::I32x4Shl,
                VImm::Shl64 => W::I64x2Shl,
                VImm::Shr16 => W::I16x8ShrU,
                VImm::Shr32 => W::I32x4ShrU,
                VImm::Shr64 => W::I64x2ShrU,
                VImm::Sar16 => W::I16x8ShrS,
                _ => W::I32x4ShrS,
            });
        }
        self.e(W::LocalSet(t));
        TX_(t)
    }
    fn vmask8(&mut self, a: TX_) -> TV {
        self.e(W::LocalGet(a.0));
        self.e(W::I8x16Bitmask);
        self.e(W::I64ExtendI32U);
        self.set64()
    }
    fn vshuf(&mut self, a: TX_, b: TX_, imm: u8, esize: u32) -> TX_ {
        // (bytes 0..16 of the choice are `a`'s, 16..32 `b`'s)
        let lanes: [u8; 16] = if esize == 8 {
            std::array::from_fn(|i| {
                if i < 8 {
                    8 * (imm & 1) + i as u8
                } else {
                    16 + 8 * ((imm >> 1) & 1) + (i - 8) as u8
                }
            })
        } else {
            std::array::from_fn(|i| {
                let lane = i / 4;
                let pick = (imm >> (2 * lane)) & 3;
                (if lane < 2 { 0 } else { 16 }) + 4 * pick + (i % 4) as u8
            })
        };
        self.shuffle(a, Some(b), lanes)
    }
    fn fop(&mut self, op: FOp, a: TV, b: TV) -> TV {
        let k = (self.op_index)(Op::F(op));
        self.e(W::I32Const(k as i32));
        self.push(a);
        self.push(b);
        self.e(W::Call(F_FOP));
        self.set64()
    }
    fn mm(&mut self, _r: usize) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn set_mm(&mut self, _r: usize, _v: TV) {
        self.unsupported = true;
    }
    fn mmx_state(&mut self, _emms: bool) {
        self.unsupported = true;
    }
    fn x87(&mut self, _i: &Instruction, _addr: Option<TV>) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn helper(&mut self, h: Helper, args: &[TV]) -> TV {
        let k = match h {
            Helper::DivU => 0,
            Helper::DivRemU => 1,
            Helper::DivS => 2,
            Helper::DivRemS => 3,
            Helper::Cpuid | Helper::Rdtsc => {
                self.unsupported = true;
                return TV::C(0);
            }
        };
        self.e(W::I32Const(k));
        for a in &args[..3] {
            self.push(*a);
        }
        self.push(args[3]);
        self.e(W::I32WrapI64);
        self.e(W::Call(F_DIV));
        let v = self.set64();
        self.after_rt();
        v
    }
    fn helper_out(&mut self, i: usize) -> TV {
        self.ctx_load64(ctx::SCRATCH + 8 * i as u64);
        self.set64()
    }
    fn if_then(&mut self, c: TB, then: &mut dyn FnMut(&mut Self)) {
        match c {
            TB::C(false) => {}
            TB::C(true) => then(self),
            TB::L(_) => {
                self.push_b(c);
                self.open(W::If(BlockType::Empty), Frame::Inner);
                self.conditional += 1;
                then(self);
                self.conditional -= 1;
                self.close();
            }
        }
    }
    fn rep_loop(&mut self, cond: RepCond, body: &mut dyn FnMut(&mut Self)) {
        const RCX: u32 = L_GPR + 1;
        // the loop reads and writes RCX itself
        self.need(1 << 1);
        self.def(1 << 1);
        self.open(W::Block(BlockType::Empty), Frame::Inner);
        self.open(W::Loop(BlockType::Empty), Frame::Inner);
        self.e(W::LocalGet(RCX));
        self.e(W::I64Eqz);
        self.e(W::BrIf(1));
        // between iterations the state is that of the instruction not yet finished: an interrupt can be taken
        self.attention_check(self.cur_ip);
        self.conditional += 1;
        self.known = None;
        body(self);
        self.conditional -= 1;
        self.e(W::LocalGet(RCX));
        self.e(W::I64Const(1));
        self.e(W::I64Sub);
        self.e(W::LocalSet(RCX));
        match cond {
            RepCond::Count => {}
            RepCond::WhileEqual => {
                let z = self.cond(Cond::E);
                self.push_b(z);
                self.e(W::I32Eqz);
                self.e(W::BrIf(1));
            }
            RepCond::WhileNotEqual => {
                let z = self.cond(Cond::E);
                self.push_b(z);
                self.e(W::BrIf(1));
            }
        }
        self.e(W::Br(0));
        self.close();
        self.close();
    }
}

struct Body<'u, 'a> {
    /// M1: per block, the planned bases checked on every way into it (since written, no call between)
    b_in: Vec<u8>,
    /// COUNT (`M1_COUNT`): per block, the base registers checked on every way into it; and as the emission goes
    m1_in: Vec<u16>,
    m1_avail: u16,
    m1_f: iced_x86::InstructionInfoFactory,
    /// (2026-11-24) the block `tree` is asked for next is entered only from where the emission is now: what is
    /// known of the flags record carries over
    carry_in: bool,
    /// (2026-11-24) per merge block: the blocks whose branches to it have been emitted, and what is known of the
    /// flags record on all of them (None once two disagree or one knows nothing)
    edge_known: std::collections::HashMap<usize, (Vec<usize>, Option<(FlagKind, u32)>)>,
    em: Emitter<'a>,
    unit: &'u Unit,
    succ: &'u [Vec<usize>],
    shape: &'u Shape,
    is_terminal: &'u dyn Fn(&Instruction) -> bool,
    /// the index of the head: not a block of guest code, but the place that branches to the entry asked for
    root: usize,
    /// this unit's slot
    slot: u32,
    /// table index of slot 0
    tbase: u32,
    /// the table that maps (address - lo) to an entry index, for indirect jumps
    table: Option<EntryTable>,
    /// offset, in the vCPU's block, of the table of indirect call targets for this unit's privilege level
    calls: u64,
    /// for each block (and the head): which locals are valid and which are dirty when it is entered. Every way
    /// into a block brings the locals to this state first.
    ins: &'u [(u32, u32)],
    /// TRIAL form T: the guest's tables the unit jumps through, in the order of their cells after the table of entries
    gotos: &'u [u64],
}

impl<'u, 'a> Body<'u, 'a> {
    /// Emit block `x` and everything it dominates. Every path of the emitted code ends in a branch.
    fn tree(&mut self, mut x: usize) {
        let mut carry_known = std::mem::take(&mut self.carry_in);
        loop {
            if self.em.over {
                return;
            }
            let header = self.shape.loop_header[x];
            let mut merges: Vec<usize> = self.shape.children[x]
                .iter()
                .copied()
                .filter(|&y| self.shape.merge[y])
                .collect();
            merges.sort_by_key(|&y| std::cmp::Reverse(self.shape.rpo[y]));
            // (the exits emitted here store what is dirty on entry to this block)
            (self.em.valid, self.em.dirty) = self.ins[x];
            // what is known of the flags record holds only if the block before is the only way here, or (2026-11-24) if
            // this is a merge block, no loop header and no entry, every forward way into it has been emitted (all
            // are inside the block that it follows), and all of them know the same
            if !std::mem::take(&mut carry_known) {
                self.em.known = None;
                if MERGE_MEET
                    && self.shape.merge[x]
                    && !header
                    && x != self.root
                    && self.unit.entry_index(self.unit.blocks[x].start).is_none()
                {
                    if let Some((seen, k)) = self.edge_known.get(&x) {
                        let all = (0..self.root).all(|b| {
                            !self.succ[b].contains(&x)
                                || self.shape.cut.contains(&(b, x))
                                || self.shape.rpo[b] == usize::MAX
                                || self.shape.rpo[b] >= self.shape.rpo[x]
                                || seen.contains(&b)
                        });
                        if all {
                            self.em.known = *k;
                            if k.is_some() {
                                MERGE_KNOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    }
                }
            }
            if header {
                self.em.open(W::Loop(BlockType::Empty), Frame::Loop(x));
                if x != self.root {
                    self.em.attention_check(self.unit.blocks[x].start);
                }
            }
            for &y in &merges {
                self.em.open(W::Block(BlockType::Empty), Frame::Followed(y));
            }
            let plain = !header && merges.is_empty();
            let next = self.block(x, plain);
            if plain {
                match next {
                    // a chain: go on in this nesting, without recursion
                    Some(t) => {
                        // (`t` has no other forward predecessor; a loop header has backward ones)
                        carry_known = !self.shape.loop_header[t];
                        x = t;
                        continue;
                    }
                    None => return,
                }
            }
            if let Some(t) = next {
                self.tree(t);
            }
            for &y in merges.iter().rev() {
                self.em.close();
                self.tree(y);
            }
            if header {
                self.em.e(W::Unreachable);
                self.em.close();
            }
            return;
        }
    }

    /// Transfer from block `x` to the code at `target`. Returns a block to emit right here (it is reached only this
    /// way), or None when a branch was emitted.
    fn goto(&mut self, x: usize, target: u64) -> Option<usize> {
        if self.em.sp_off.contains(&(x, target)) {
            // form M3: this way arrives at another depth of the stack than the target was planned at
            self.em.count(720);
            self.em.e(W::I32Const(0));
            self.em.e(W::LocalSet(L_SOK));
        }
        let t = match self.unit.index.get(&target) {
            Some(&t)
                if self.succ[x].contains(&t)
                    && !self.shape.cut.contains(&(x, t))
                    && self.shape.rpo[t] != usize::MAX =>
            {
                t
            }
            _ => {
                match self.unit.entry_index(target) {
                    // another entry of this function: through the head, staying inside
                    Some(k) => {
                        self.em.attention_check(target);
                        self.to_entry(k);
                    }
                    // a jump out of the function: a tail call
                    None => match (self.em.slot_for)(target) {
                        Some((slot, orig)) => self.tail_call(target, slot, orig),
                        None => self.call_exit(TV::A(target), 2),
                    },
                }
                return None;
            }
        };
        self.reconcile(t);
        if self.shape.rpo[t] <= self.shape.rpo[x] {
            let k = self
                .em
                .frames
                .iter()
                .rposition(|f| *f == Frame::Loop(t))
                .expect("loop frame");
            self.em.e(W::Br(self.em.depth_of(k)));
            None
        } else if self.shape.merge[t] {
            // (what is known of the flags record on this way into the merge block)
            let here = if self.em.conditional == 0 {
                self.em.known
            } else {
                None
            };
            let e = self
                .edge_known
                .entry(t)
                .or_insert_with(|| (Vec::new(), here));
            if !e.0.contains(&x) {
                e.0.push(x);
            }
            if e.1 != here {
                e.1 = None;
            }
            let k = self
                .em
                .frames
                .iter()
                .rposition(|f| *f == Frame::Followed(t))
                .expect("merge frame");
            self.em.e(W::Br(self.em.depth_of(k)));
            None
        } else {
            Some(t)
        }
    }

    /// Bring the locals to the state block `t` is entered in (code for the edge to it).
    fn reconcile(&mut self, t: usize) {
        let (valid, dirty) = self.ins[t];
        self.em.state_cat = 6;
        self.em.load_bits(valid & !self.em.valid);
        self.em.store_bits(self.em.dirty & !dirty);
        self.em.state_cat = 2;
    }

    /// Continue at entry `k` of this unit: back to the head.
    fn to_entry(&mut self, k: u32) {
        let back = self.em.cat_begin(5);
        self.reconcile(self.root);
        self.em.e(W::I32Const(k as i32));
        self.em.e(W::LocalSet(L_ENTRY));
        let f = self
            .em
            .frames
            .iter()
            .rposition(|f| *f == Frame::Loop(self.root))
            .expect("head frame");
        self.em.e(W::Br(self.em.depth_of(f)));
        self.em.cat_end(back);
    }

    /// The head: branch to the entry asked for.
    fn head(&mut self) {
        let back = self.em.cat_begin(5);
        // (an index that is not an entry leaves as we came: the prologue has prepared that)
        let depth = |em: &Emitter, f: Frame| {
            em.depth_of(em.frames.iter().rposition(|x| *x == f).expect("frame"))
        };
        let targets: Vec<u32> = self
            .unit
            .entries
            .iter()
            .map(|e| depth(&self.em, Frame::Followed(self.unit.index[e])))
            .collect();
        let default = depth(&self.em, Frame::Exit);
        self.em.e(W::LocalGet(L_ENTRY));
        self.em.e(W::BrTable(targets.into(), default));
        self.em.cat_end(back);
    }

    /// Call the unit in the table slot on the stack (an i32), for the guest call to `target` that returns to `next`.
    fn call_slot(&mut self, target: TV, next: u64) {
        let back = self.em.cat_begin(5);
        let slot = self.em.t32();
        self.em.e(W::LocalSet(slot));
        self.em.calls += 1;
        self.em.sync();
        // form M3 (guard): the stack pointer as it is when the callee begins (the return address is pushed)
        let sp0 = self.em.sp_plan.is_some().then(|| {
            let t = self.em.t64();
            self.em.ctx_load64(ctx::GPR + 32);
            self.em.e(W::LocalSet(t));
            t
        });
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(ctx::RIP, 3)));
        self.em.ctx_addr();
        self.em.e(W::I32Const(0));
        self.em.e(W::I32Store(ma(ctx::ENTRY, 2)));
        self.em.e(W::LocalGet(slot));
        self.em.e(W::CallIndirect {
            type_index: 0,
            table_index: 0,
        });
        self.em.e(W::LocalSet(L_E));
        // the callee may have written anything
        self.em.valid = 0;
        self.em.known = None;
        // the callee left for the dispatcher, or returned somewhere else than after the call
        self.em.e(W::LocalGet(L_E));
        self.em.ctx_load64(ctx::RIP);
        self.em.push(TV::A(next));
        self.em.e(W::I64Ne);
        self.em.e(W::I32Or);
        self.em.open_if(false);
        // (if the callee did not start, the dispatcher is at the target of a call)
        self.em.ctx_addr();
        self.em.ctx_load64(ctx::RIP);
        self.em.push(target);
        self.em.e(W::I64Eq);
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.ctx_load64(ctx::RIP);
        let r = self.em.set64();
        self.em.exit(r, EXITED, why::CALLEE_LEFT);
        self.em.close();
        if let Some(t) = sp0 {
            // form M3 (guard): the callee came back to the right address; if it did not leave the stack pointer
            // where a return leaves it, what the plan says about the stack no longer holds for this activation:
            // from here on every stack reference is looked up as any other
            self.em.ctx_load64(ctx::GPR + 32);
            self.em.e(W::LocalGet(t));
            self.em.e(W::I64Const(8));
            self.em.e(W::I64Add);
            self.em.e(W::I64Ne);
            self.em.e(W::If(BlockType::Empty));
            self.em.count(728);
            self.em.e(W::I32Const(0));
            self.em.e(W::LocalSet(L_SOK));
            self.em.e(W::End);
        }
        self.em.cat_end(back);
    }

    /// The guest jumps to another function: this activation ends and that function's begins (a wasm tail call; its
    /// return is this function's return).
    fn tail_call(&mut self, target: u64, slot: u32, orig: u64) {
        self.callee_delta(target, orig);
        self.em.e(W::I32Const((self.tbase + slot) as i32));
        self.tail_call_slot(TV::A(target));
    }

    /// Tell the unit about to be called where its code is now: it was translated with its entry at `orig`, and is
    /// called at `target` of this unit's code.
    fn callee_delta(&mut self, target: u64, orig: u64) {
        self.em.ctx_addr();
        self.em.e(W::LocalGet(L_DELTA));
        self.em.e(W::I64Const(target.wrapping_sub(orig) as i64));
        self.em.e(W::I64Add);
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
    }

    /// The tail call to the unit whose table index is on the stack.
    fn tail_call_slot(&mut self, target: TV) {
        let back = self.em.cat_begin(5);
        let index = self.em.t32();
        self.em.e(W::LocalSet(index));
        self.em.state_cat = 7;
        self.em.store_bits(self.em.dirty);
        self.em.state_cat = 2;
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(ctx::RIP, 3)));
        self.em.ctx_addr();
        self.em.e(W::I32Const(0));
        self.em.e(W::I32Store(ma(ctx::ENTRY, 2)));
        // (2: the target of a jump out of a function, which may or may not be the entry of one)
        self.em.ctx_addr();
        self.em.e(W::I32Const(2));
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.ctx_addr();
        self.em.ctx_load32(ctx::DEPTH);
        self.em.e(W::I32Const(1));
        self.em.e(W::I32Sub);
        self.em.e(W::I32Store(ma(ctx::DEPTH, 2)));
        // (if the slot is empty, nothing runs: the dispatcher continues at the target)
        self.em.ctx_addr();
        self.em.e(W::I32Const(why::NO_UNIT as i32));
        self.em.e(W::I32Store(ma(ctx::WHY, 2)));
        self.em.e(W::LocalGet(index));
        self.em.e(W::ReturnCallIndirect {
            type_index: 0,
            table_index: 0,
        });
        self.em.cat_end(back);
    }

    /// Leaves in `L_E` the table index of the unit for the function at `v`, or a negative number if there is none
    /// now: from the table of call targets, or from the runtime (which fills the table).
    fn unit_index(&mut self, v: TV) {
        let back = self.em.cat_begin(5);
        let k = self.em.t32();
        self.em.push(v);
        self.em.e(W::I32WrapI64);
        self.em.e(W::I32Const(2));
        self.em.e(W::I32ShrU);
        self.em.e(W::I32Const(CALLS as i32 - 1));
        self.em.e(W::I32And);
        self.em.e(W::I32Const(5));
        self.em.e(W::I32Shl);
        let c = self.em.ctx_plus();
        self.em.e(W::LocalTee(k));
        self.em.e(W::I64Load(ma(c + self.calls, 3)));
        self.em.push(v);
        self.em.e(W::I64Eq);
        self.em.open_if(true);
        self.em.e(W::LocalGet(k));
        self.em.e(W::I32Load(ma(c + self.calls + 8, 2)));
        self.em.e(W::I32Const(1));
        self.em.e(W::I32Sub);
        self.em.e(W::LocalSet(L_E));
        // (where the callee's code is now; on a miss the runtime writes it)
        self.em.ctx_addr();
        self.em.e(W::LocalGet(k));
        self.em.e(W::I64Load(ma(c + self.calls + 16, 3)));
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
        self.em.e(W::Else);
        self.em.push(v);
        self.em.e(W::Call(F_SLOT));
        self.em.e(W::LocalTee(L_E));
        self.em.e(W::I32Const(0));
        self.em.e(W::I32GeS);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        self.em.e(W::LocalGet(L_E));
        self.em.e(W::I32Const(self.tbase as i32));
        self.em.e(W::I32Add);
        self.em.e(W::LocalSet(L_E));
        self.em.close();
        self.em.close();
        self.em.cat_end(back);
    }

    /// Leave for the dispatcher at the target of a call.
    fn call_exit(&mut self, target: TV, kind: i32) {
        self.em.ctx_addr();
        self.em.e(W::I32Const(kind));
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.exit(target, EXITED, why::NO_UNIT);
    }

    /// `goto` where the result cannot be handed back: emit the block here.
    fn goto_now(&mut self, x: usize, target: u64) {
        if let Some(t) = self.goto(x, target) {
            // (2026-11-24) `t` is reached only from here (it is no merge, and no loop header: `goto` says so), so what
            // is known of the flags record here holds there. It was forgotten: the conditions there then called the
            // runtime for the flags. Counted, Go at 16 processors: 15.8 G such calls in a run, 85% of them of a
            // record of a kind translated code computes itself (sub, add, logic).
            self.carry_in = !self.shape.loop_header[t];
            self.tree(t);
        }
    }

    /// The instruction at RIP is run by the reference.
    fn interp_exit(&mut self, at: u64) {
        self.em.interp_exits += 1;
        self.em.ctx_addr();
        self.em.e(W::I32Const(1));
        self.em.e(W::I32Store(ma(ctx::STEP, 2)));
        self.em.exit(TV::A(at), EXITED, why::REFERENCE);
    }

    /// The code of block `x`. Returns the block that continues it in the same nesting, if `tail` allows one.
    fn block(&mut self, x: usize, tail: bool) -> Option<usize> {
        if x == self.root {
            return self.block_body(x, tail);
        }
        // The exits of the block. The set of written locals grows from instruction to instruction; the exits for
        // the successive sets are chained, each writing what its set adds and falling into the exit of the set
        // before, so that a block has one store per written register, not one per place that can leave. A place
        // that leaves with a set not foreseen here writes its own.
        let mut masks: Vec<u32> = Vec::new();
        let mut d = self.ins[x].1;
        for i in &self.unit.blocks[x].insns {
            if masks.last().is_none_or(|l| *l != d) {
                masks.push(d);
            }
            if (self.is_terminal)(i) {
                break;
            }
            let (flow, info) = crate::probe::probe(i);
            if matches!(
                flow,
                crate::probe::FlowKind::Call(_) | crate::probe::FlowKind::CallInd
            ) {
                // (after a call nothing is written yet: the chain ends here)
                break;
            }
            d |= (info.gpr_def | info.gpr_cdef) as u32
                | if info.flags_kill || info.flags_cond_write {
                    FLAGS
                } else {
                    0
                };
        }
        if masks.last().is_none_or(|l| *l != d) {
            masks.push(d);
        }
        self.em.open(W::Block(BlockType::Empty), Frame::Inner);
        let first = self.em.frames.len();
        for &m in &masks {
            self.em.open(W::Block(BlockType::Empty), Frame::Shared(m));
        }
        let r = self.block_body(x, tail);
        if r.is_some() {
            // the code goes on after the exits
            self.em.e(W::Br(masks.len() as u32));
        }
        // TRIAL E2: an exit of the chain writes its part only if some place branches to it or to one after it
        // (most places that could leave no longer do: the glue throws for them)
        let used = self
            .em
            .shared_used
            .iter()
            .filter(|&&f| f >= first)
            .map(|&f| f - first)
            .max();
        self.em.shared_used.retain(|&f| f < first);
        for k in (0..masks.len()).rev() {
            self.em.close();
            if used.is_some_and(|u| k <= u) {
                self.em.state_cat = 8;
                self.em
                    .store_bits(masks[k] & !if k > 0 { masks[k - 1] } else { 0 });
                self.em.state_cat = 2;
            }
        }
        if used.is_some() {
            let back = self.em.cat_begin(3);
            self.em.ctx_addr();
            self.em.e(W::LocalGet(L_WHY));
            self.em.e(W::I32Store(ma(ctx::WHY, 2)));
            let k = self
                .em
                .frames
                .iter()
                .position(|f| *f == Frame::Exit)
                .expect("exit frame");
            self.em.e(W::Br(self.em.depth_of(k)));
            self.em.cat_end(back);
        } else {
            // (nothing arrives here)
            self.em.e(W::Unreachable);
        }
        self.em.close();
        r
    }

    fn block_body(&mut self, x: usize, tail: bool) -> Option<usize> {
        if x == self.root {
            self.head();
            return None;
        }
        let blk = &self.unit.blocks[x];
        (self.em.valid, self.em.dirty) = self.ins[x];
        if REGION_COUNT {
            // COUNT (region counts): the block's guest instructions, added to the unit's word in this vCPU's cell
            let n = blk
                .insns
                .iter()
                .take_while(|i| !(self.is_terminal)(i))
                .count() as i64;
            let w = CELLS_OFF + self.slot as u64 * CELL_BYTES + 24;
            self.em.e(W::LocalGet(L_CTX));
            self.em.e(W::LocalGet(L_CTX));
            self.em.e(W::I64Load(ma(w, 3)));
            self.em.e(W::I64Const(n));
            self.em.e(W::I64Add);
            self.em.e(W::I64Store(ma(w, 3)));
        }
        if self.em.cover != 0 {
            // DIAGNOSTIC: the block's mark
            self.em.e(W::I32Const((self.em.cover + x as u64) as i32));
            self.em.e(W::I32Const(1));
            self.em.e(W::I32Store8(ma(0, 0)));
        }
        let mut block_stored = false;
        if M1_COUNT {
            self.m1_avail = self.m1_in.get(x).copied().unwrap_or(0);
        }
        for (n, i) in blk.insns.iter().enumerate() {
            if M1_COUNT && !(self.is_terminal)(i) {
                let c = m1_step(i, &mut self.m1_avail, &mut self.m1_f);
                for (k, &v) in c.iter().enumerate() {
                    if v != 0 {
                        self.em.e(W::LocalGet(L_CTX));
                        self.em.e(W::LocalGet(L_CTX));
                        self.em.e(W::I64Load(ma(M1_OFF + 8 * k as u64, 3)));
                        self.em.e(W::I64Const(v as i64));
                        self.em.e(W::I64Add);
                        self.em.e(W::I64Store(ma(M1_OFF + 8 * k as u64, 3)));
                    }
                }
            }
            if self.em.over {
                return None;
            }
            // TRIAL form T: a jump through a table of the guest that was read at translation: the guest's own index
            // gives the entry (no read of the guest's table, no search by address); anything else goes the usual way
            if let Some(table) = self.table {
                use iced_x86::{Mnemonic, OpKind, Register};
                if i.mnemonic() == Mnemonic::Jmp
                    && i.op0_kind() == OpKind::Memory
                    && i.memory_base() == Register::None
                    && i.memory_index() != Register::None
                    && i.memory_index_scale() == 8
                    && !(self.is_terminal)(i)
                {
                    if let Some(no) = self
                        .gotos
                        .iter()
                        .position(|t| *t == i.memory_displacement64())
                    {
                        let (r, _, _) = crate::sem::gpr_info(i.memory_index());
                        let idx = crate::sem::get_reg(&mut self.em, r, 8, false);
                        self.em.sync();
                        self.em.attention_check(i.ip());
                        self.em.open(W::Block(BlockType::Empty), Frame::Inner);
                        self.em.e(W::LocalGet(L_LEAVE));
                        self.em.e(W::BrIf(0));
                        self.em.push(idx);
                        self.em.e(W::I64Const(256));
                        self.em.e(W::I64LtU);
                        self.em.open(W::If(BlockType::Empty), Frame::Inner);
                        self.em.ctx_addr();
                        self.em.e(W::I32Load(ma(
                            CELLS_OFF + self.slot as u64 * CELL_BYTES + 16,
                            2,
                        )));
                        self.em.push(idx);
                        self.em.e(W::I32WrapI64);
                        self.em.e(W::I32Const(3));
                        self.em.e(W::I32Shl);
                        self.em.e(W::I32Add);
                        self.em.e(W::I32Load(ma(
                            ((table.mask as u64 + 1) + 256 * no as u64) * 8,
                            2,
                        )));
                        self.em.e(W::LocalTee(L_E));
                        self.em.e(W::I32Const(-1));
                        self.em.e(W::I32Ne);
                        self.em.open(W::If(BlockType::Empty), Frame::Inner);
                        if self.em.sp_plan.is_some() {
                            self.em.off_plan(L_E);
                        }
                        self.em.e(W::LocalGet(L_E));
                        self.em.e(W::LocalSet(L_ENTRY));
                        let f = self
                            .em
                            .frames
                            .iter()
                            .rposition(|f| *f == Frame::Loop(self.root))
                            .expect("head frame");
                        self.em.e(W::Br(self.em.depth_of(f)));
                        self.em.close();
                        self.em.close();
                        self.em.close();
                    }
                }
            }
            let last = n + 1 == blk.insns.len();
            let here = i.ip();
            let next = i.next_ip();
            if (self.is_terminal)(i) {
                self.interp_exit(here);
                return None;
            }
            // TRIAL form I: the time-stamp counter is read through the runtime; the unit is not left
            if matches!(
                i.mnemonic(),
                iced_x86::Mnemonic::Rdtsc | iced_x86::Mnemonic::Rdtscp
            ) {
                self.em.n64 = 0;
                self.em.n32 = 0;
                self.em.cur_ip = here;
                self.em.e(W::I32Const(-1));
                self.em.e(W::I64Const(0));
                self.em.e(W::I64Const(0));
                self.em.e(W::Call(F_FOP));
                let t = self.em.set64();
                self.em.push(t);
                self.em.e(W::I64Const(0xffff_ffff));
                self.em.e(W::I64And);
                let lo = self.em.set64();
                crate::sem::put_reg(&mut self.em, 0, 8, false, lo);
                self.em.push(t);
                self.em.e(W::I64Const(32));
                self.em.e(W::I64ShrU);
                let hi = self.em.set64();
                crate::sem::put_reg(&mut self.em, 2, 8, false, hi);
                if i.mnemonic() == iced_x86::Mnemonic::Rdtscp {
                    self.em.e(W::I32Const(-2));
                    self.em.e(W::I64Const(0));
                    self.em.e(W::I64Const(0));
                    self.em.e(W::Call(F_FOP));
                    let aux = self.em.set64();
                    crate::sem::put_reg(&mut self.em, 1, 8, false, aux);
                }
                if last {
                    return self.tail(x, next, tail);
                }
                continue;
            }
            // (2026-11-24) a read of a segment selector or of CR2 (see `reads_sel_or_cr2`)
            if reads_sel_or_cr2(i) {
                use iced_x86::Register;
                let src = i.op1_register();
                if src == Register::CR2 && self.em.tlb != TLB_OFF {
                    self.interp_exit(here);
                    return None;
                }
                self.em.n64 = 0;
                self.em.n32 = 0;
                self.em.cur_ip = here;
                self.em.ctx_addr();
                if src == Register::CR2 {
                    self.em.e(W::I64Load(ma(ctx::CR2, 3)));
                } else {
                    let k = match src {
                        Register::ES => 0,
                        Register::CS => 1,
                        Register::SS => 2,
                        Register::DS => 3,
                        Register::FS => 4,
                        _ => 5,
                    };
                    self.em.e(W::I32Load16U(ma(ctx::SEL + 2 * k, 1)));
                    self.em.e(W::I64ExtendI32U);
                }
                let v = self.em.set64();
                let (r, size, high) = crate::sem::gpr_info(i.op0_register());
                crate::sem::put_reg(&mut self.em, r, size, high, v);
                if last {
                    return self.tail(x, next, tail);
                }
                continue;
            }
            // (2026-11-24) swapgs in kernel code: the GS base and the base kept for it change places in the context
            // block. (In user code the instruction faults: the reference runs it.)
            if i.mnemonic() == iced_x86::Mnemonic::Swapgs {
                if self.em.tlb != TLB_OFF {
                    self.interp_exit(here);
                    return None;
                }
                self.em.ctx_addr();
                self.em.ctx_load64(ctx::KGS_BASE);
                self.em.ctx_addr();
                self.em.ctx_load64(ctx::GS_BASE);
                self.em.e(W::I64Store(ma(ctx::KGS_BASE, 3)));
                self.em.e(W::I64Store(ma(ctx::GS_BASE, 3)));
                if last {
                    return self.tail(x, next, tail);
                }
                continue;
            }
            // TRIAL form I: cli and sti in kernel code change the interrupt flag in the context block and go on
            if matches!(
                i.mnemonic(),
                iced_x86::Mnemonic::Cli | iced_x86::Mnemonic::Sti
            ) {
                let sti = i.mnemonic() == iced_x86::Mnemonic::Sti;
                // (in user code the instruction may fault; after `sti` one instruction runs before an interrupt
                // can be taken: if that instruction is the reference's, so is this one)
                let reference_next = blk.insns.get(n + 1).is_none_or(|j| {
                    (self.is_terminal)(j)
                        || matches!(
                            j.mnemonic(),
                            iced_x86::Mnemonic::Cli | iced_x86::Mnemonic::Sti
                        )
                });
                if self.em.tlb != TLB_OFF || (sti && reference_next) {
                    self.interp_exit(here);
                    return None;
                }
                if sti {
                    // an interrupt may be waiting for this: the reference runs the instruction
                    self.em.ctx_load32(ctx::DEFER);
                    self.em.open_if(false);
                    self.em.interp_exits += 1;
                    self.em.ctx_addr();
                    self.em.e(W::I32Const(1));
                    self.em.e(W::I32Store(ma(ctx::STEP, 2)));
                    self.em.exit(TV::A(here), EXITED, why::REFERENCE);
                    self.em.close();
                }
                self.em.ctx_addr();
                self.em.ctx_load64(ctx::RFLAGS_OTHER);
                if sti {
                    self.em.e(W::I64Const(rflags::IF as i64));
                    self.em.e(W::I64Or);
                } else {
                    self.em.e(W::I64Const(!rflags::IF as i64));
                    self.em.e(W::I64And);
                }
                self.em.e(W::I64Store(ma(ctx::RFLAGS_OTHER, 3)));
                if last {
                    return self.tail(x, next, tail);
                }
                continue;
            }
            let frames = self.em.frames.len();
            let mut attempts = 0;
            let flow = loop {
                let mark = self.em.code.len();
                let before = (self.em.valid, self.em.dirty, self.em.known);
                let cats = (self.em.cat_bytes, self.em.cat);
                self.em.n64 = 0;
                self.em.n32 = 0;
                self.em.nx = 0;
                self.em.unsupported = false;
                self.em.has_store = false;
                self.em.locked = None;
                self.em.is_locked = crate::step::is_locked(i);
                self.em.last_w = None;
                self.em.miss_tag = None;
                self.em.cur_ip = here;
                self.em.sp_prov.clear();
                self.em.b_prov.clear();
                // (the first instruction of a block starts with no check up to date; a second attempt at an
                // instruction starts as the first did)
                if n == 0 && self.em.b_ip != here {
                    self.em.b_val = self.b_in.get(x).copied().unwrap_or(0);
                }
                if self.em.b_ip == here {
                    self.em.b_val = self.em.b_saved;
                } else {
                    self.em.b_saved = self.em.b_val;
                    self.em.b_ip = here;
                }
                let allow = self.em.b_allow.get(&here).copied().unwrap_or(0);
                self.em.b_off = i.is_string_instruction() || allow == 0;
                self.em.b_now = allow;
                self.em.sp_cur = self.em.sp_plan.as_ref().and_then(|p| p.get(&here).copied());
                self.em.start_dirty = self.em.dirty;
                self.em.redo_use = 0;
                self.em.redo_def = 0;
                let flow = sem::exec(&mut self.em, i);
                if let Some((frame, _)) = self.em.locked.take() {
                    // the end of the retry loop (if nothing went wrong while the instruction was translated)
                    if self.em.frames.len() == frame + 1 {
                        self.em.close();
                    } else {
                        self.em.unsupported = true;
                    }
                }
                self.em.is_locked = false;
                let redo = self.em.redo_use | self.em.redo_def;
                attempts += 1;
                let failed = self.em.unsupported
                    || matches!(
                        flow,
                        Flow::Unsupported | Flow::Exception(..) | Flow::Syscall | Flow::Halt
                    )
                    || (redo != 0 && attempts > 3);
                if failed || redo != 0 {
                    // take the instruction's code back
                    self.em.code.truncate(mark);
                    while self.em.local_at.last().is_some_and(|p| *p as usize >= mark) {
                        self.em.local_at.pop();
                    }
                    self.em.frames.truncate(frames);
                    self.em.hints.retain(|h| (h.0 as usize) < mark);
                    self.em.conditional = 0;
                    (self.em.valid, self.em.dirty, self.em.known) = before;
                    (self.em.cat_bytes, self.em.cat) = cats;
                    self.em.cat_mark = mark;
                    if failed {
                        self.interp_exit(here);
                        return None;
                    }
                    // again, with the registers of its conditional parts loaded, and those it writes there counted
                    // as written from its start
                    let (use_, def) = (self.em.redo_use, self.em.redo_def);
                    self.em.load_bits((use_ | def) & !self.em.valid);
                    self.em.dirty |= def;
                    continue;
                }
                break flow;
            };
            // Code that was written is looked at where control is transferred (the processor's rule: new code is
            // seen at the next branch): once, at the end of a block that stored.
            block_stored |= self.em.has_store;
            let leave_to = |b: &mut Self, rip: TV| {
                if block_stored && last {
                    b.em.e(W::LocalGet(L_LEAVE));
                    b.em.open_if(false);
                    b.em.exit(rip, EXITED, why::CODE_WRITTEN);
                    b.em.close();
                }
            };
            match flow {
                Flow::Next => {
                    leave_to(self, TV::A(next));
                    if last {
                        debug_assert!(matches!(i.flow_control(), FlowControl::Next));
                        return self.tail(x, next, tail);
                    }
                }
                Flow::Jump(t) => {
                    leave_to(self, TV::A(t));
                    return self.tail(x, t, tail);
                }
                Flow::Branch(c, t) => {
                    match c {
                        // (a condition known here still looks for written code first, as every other transfer
                        // does: it may go into translated code of a page the block has just written)
                        TB::C(true) => {
                            leave_to(self, TV::A(t));
                            return self.tail(x, t, tail);
                        }
                        TB::C(false) => {
                            leave_to(self, TV::A(next));
                            return self.tail(x, next, tail);
                        }
                        TB::L(_) => {
                            if block_stored {
                                // (where the branch goes is decided after the check)
                                self.em.e(W::LocalGet(L_LEAVE));
                                self.em.open_if(false);
                                self.em.push_b(c);
                                self.em.e(W::If(BlockType::Result(ValType::I64)));
                                self.em.push(TV::A(t));
                                self.em.e(W::Else);
                                self.em.push(TV::A(next));
                                self.em.e(W::End);
                                let r = self.em.set64();
                                self.em.exit(r, EXITED, why::CODE_WRITTEN);
                                self.em.close();
                            }
                            self.em.push_b(c);
                            self.em.open(W::If(BlockType::Empty), Frame::Inner);
                            let fork = (self.em.valid, self.em.dirty, self.em.known);
                            self.goto_now(x, t);
                            (self.em.valid, self.em.dirty, self.em.known) = fork;
                            self.em.close();
                            return self.tail(x, next, tail);
                        }
                    }
                }
                Flow::Call(t) => {
                    leave_to(self, TV::A(t));
                    match (self.em.slot_for)(t) {
                        None => {
                            self.call_exit(TV::A(t), 1);
                            return None;
                        }
                        Some((slot, orig)) => {
                            self.callee_delta(t, orig);
                            self.em.e(W::I32Const((self.tbase + slot) as i32));
                            self.call_slot(TV::A(t), next);
                            return self.tail(x, next, tail);
                        }
                    }
                }
                Flow::CallInd(v) => {
                    leave_to(self, v);
                    // the unit for the target, if there is one now
                    self.unit_index(v);
                    self.em.e(W::LocalGet(L_E));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32LtS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.call_exit(v, 1);
                    self.em.close();
                    self.em.e(W::LocalGet(L_E));
                    self.call_slot(v, next);
                    return self.tail(x, next, tail);
                }
                Flow::JumpInd(v) => {
                    leave_to(self, v);
                    // every way on needs the context block current
                    self.em.sync();
                    self.em.attention_check(here);
                    if let Some(table) = self.table {
                        // a target that is an entry of this function: through the head
                        let size = self.unit.hi - self.unit.lo;
                        let off = self.em.t64();
                        let at = self.em.t32();
                        self.em.push(v);
                        self.em.e(W::LocalGet(L_DELTA));
                        self.em.e(W::I64Sub);
                        self.em.e(W::I64Const(self.unit.lo as i64));
                        self.em.e(W::I64Sub);
                        self.em.e(W::LocalTee(off));
                        self.em.e(W::I64Const(size as i64));
                        self.em.e(W::I64LtU);
                        self.em.open(W::If(BlockType::Empty), Frame::Inner);
                        // the table's cells are (offset, entry index); an offset is in the first cell free at or
                        // after its own when it was put in, so it is looked for from there to the first empty cell
                        let h = self.em.t32();
                        self.em.e(W::LocalGet(off));
                        self.em.e(W::I32WrapI64);
                        self.em.e(W::I32Const(table.multiplier as i32));
                        self.em.e(W::I32Mul);
                        self.em.e(W::I32Const(table.shift as i32));
                        self.em.e(W::I32ShrU);
                        self.em.e(W::LocalSet(h));
                        self.em.open(W::Block(BlockType::Empty), Frame::Inner);
                        self.em.open(W::Loop(BlockType::Empty), Frame::Inner);
                        // (the table is this vCPU's: its offset is in the unit's verification cell)
                        self.em.e(W::LocalGet(h));
                        self.em.e(W::I32Const(3));
                        self.em.e(W::I32Shl);
                        self.em.ctx_addr();
                        self.em.e(W::I32Load(ma(
                            CELLS_OFF + self.slot as u64 * CELL_BYTES + 16,
                            2,
                        )));
                        self.em.e(W::I32Add);
                        self.em.e(W::LocalTee(at));
                        self.em.e(W::I32Load(ma(0, 2)));
                        self.em.e(W::LocalTee(L_E));
                        self.em.e(W::LocalGet(off));
                        self.em.e(W::I32WrapI64);
                        self.em.e(W::I32Eq);
                        self.em.open(W::If(BlockType::Empty), Frame::Inner);
                        self.em.e(W::LocalGet(at));
                        self.em.e(W::I32Load(ma(4, 2)));
                        self.em.e(W::LocalSet(L_ENTRY));
                        if self.em.sp_plan.is_some() {
                            self.em.off_plan(L_ENTRY);
                        }
                        let f = self
                            .em
                            .frames
                            .iter()
                            .rposition(|f| *f == Frame::Loop(self.root))
                            .expect("head frame");
                        self.em.e(W::Br(self.em.depth_of(f)));
                        self.em.close();
                        // an empty cell: not an entry
                        self.em.e(W::LocalGet(L_E));
                        self.em.e(W::I32Const(-1));
                        self.em.e(W::I32Eq);
                        self.em.e(W::BrIf(1));
                        self.em.e(W::LocalGet(h));
                        self.em.e(W::I32Const(1));
                        self.em.e(W::I32Add);
                        self.em.e(W::I32Const(table.mask as i32));
                        self.em.e(W::I32And);
                        self.em.e(W::LocalSet(h));
                        self.em.e(W::Br(0));
                        self.em.close();
                        self.em.close();
                        self.em.close();
                    }
                    // another function (a tail call through a pointer, a stub of the dynamic linker): its unit, if
                    // there is one now
                    self.unit_index(v);
                    self.em.e(W::LocalGet(L_E));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32GeS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.em.e(W::LocalGet(L_E));
                    self.tail_call_slot(v);
                    self.em.close();
                    // a place in this function that is not an entry yet (the dispatcher learns it), or code with no
                    // unit
                    self.em.ctx_addr();
                    self.em.e(W::I32Const(self.slot as i32 + 1));
                    self.em.e(W::I32Store(ma(ctx::JSLOT, 2)));
                    self.em.ctx_addr();
                    self.em.e(W::LocalGet(L_DELTA));
                    self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
                    self.em.exit(v, EXITED, why::INDIRECT_JUMP);
                    return None;
                }
                Flow::Ret(v) => {
                    leave_to(self, v);
                    self.em.exit(v, RETURNED, why::RETURNED);
                    return None;
                }
                Flow::Unsupported | Flow::Exception(..) | Flow::Syscall | Flow::Halt => {
                    unreachable!()
                }
            }
        }
        unreachable!("a block has at least one instruction")
    }

    fn tail(&mut self, x: usize, target: u64, tail: bool) -> Option<usize> {
        if tail {
            self.goto(x, target)
        } else {
            self.goto_now(x, target);
            None
        }
    }
}

/// For each block, the state of the locals it is entered in: valid = what every way into it has valid, dirty = what
/// some way into it has dirty (and all have valid). Computed from what the instructions read and write; the code
/// for each edge then makes the real state match (`Body::reconcile`), so a wrong prediction costs time, not
/// correctness.
/// TRIAL form K1: how many general registers stay in locals from block to block.
const KEEP: usize = 6;
/// The same for units of the form for several vCPUs (the block's place is a variable, which takes a register of its
/// own). (2026-11-24: 4 was tried; alternated with 6, the differences in all four workloads were within their spread.)
const KEEP_MULTI: usize = 6;

/// TRIAL form K1: the KEEP general registers the unit's instructions use or write most (bit r for register r).
fn kept_registers(unit: &Unit, is_terminal: &dyn Fn(&Instruction) -> bool, keep: usize) -> u32 {
    use crate::probe::probe;
    let mut n = [0u32; 16];
    for b in &unit.blocks {
        for i in b.insns.iter().take_while(|i| !is_terminal(i)) {
            let (_, info) = probe(i);
            let t = (info.gpr_use | info.gpr_def | info.gpr_cdef) as u32;
            for (r, c) in n.iter_mut().enumerate() {
                *c += (t >> r) & 1;
            }
        }
    }
    let mut order: Vec<usize> = (0..16).filter(|&r| n[r] > 0).collect();
    order.sort_by_key(|&r| std::cmp::Reverse(n[r]));
    order.into_iter().take(keep).fold(0, |m, r| m | 1 << r)
}

fn entry_states(
    unit: &Unit,
    succ: &[Vec<usize>],
    shape: &Shape,
    root: usize,
    is_terminal: &dyn Fn(&Instruction) -> bool,
) -> Vec<(u32, u32)> {
    use crate::probe::{FlowKind, probe};
    let n = succ.len();
    // what a block does to (valid, dirty)
    let effect: Vec<Vec<(u32, u32, bool)>> = (0..root)
        .map(|b| {
            unit.blocks[b]
                .insns
                .iter()
                .take_while(|i| !is_terminal(i))
                .map(|i| {
                    let (flow, info) = probe(i);
                    let f = |on: bool| if on { FLAGS } else { 0 };
                    let def = (info.gpr_def | info.gpr_cdef) as u32
                        | f(info.flags_kill || info.flags_cond_write);
                    let used = info.gpr_use as u32
                        | f(info.flags_use || info.flags_merge || info.flags_cond_write);
                    (
                        used | def,
                        def,
                        matches!(flow, FlowKind::Call(_) | FlowKind::CallInd),
                    )
                })
                .collect()
        })
        .collect();
    let out = |b: usize, (mut v, mut d): (u32, u32)| -> (u32, u32) {
        if b == root {
            return (0, 0);
        }
        for &(touched, def, call) in &effect[b] {
            v |= touched;
            d |= def;
            if call {
                (v, d) = (0, 0);
            }
        }
        (v, d)
    };
    let mut preds = vec![Vec::new(); n];
    for (x, ss) in succ.iter().enumerate() {
        for &y in ss {
            if !shape.cut.contains(&(x, y)) && shape.rpo[x] != usize::MAX {
                preds[y].push(x);
            }
        }
    }
    let mut order: Vec<usize> = (0..n).filter(|b| shape.rpo[*b] != usize::MAX).collect();
    order.sort_by_key(|b| shape.rpo[*b]);
    let mut ins = vec![(ALL, 0u32); n];
    ins[root] = (0, 0);
    // valid: what all predecessors agree on
    loop {
        let mut changed = false;
        for &b in &order {
            if b == root {
                continue;
            }
            let v = preds[b].iter().fold(ALL, |acc, &p| acc & out(p, ins[p]).0);
            if v != ins[b].0 {
                ins[b].0 = v;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // dirty: what any predecessor may have written
    loop {
        let mut changed = false;
        for &b in &order {
            if b == root {
                continue;
            }
            let d = preds[b].iter().fold(0, |acc, &p| acc | out(p, ins[p]).1) & ins[b].0;
            if d != ins[b].1 {
                ins[b].1 = d;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    ins
}

/// The shape of a table in linear memory (each vCPU has its own, at an offset kept in the unit's verification cell)
/// that maps the offset of an entry (its address minus the unit's lowest) to the entry's index: cells of
/// (offset: u32, index: u32); an offset is in the first free cell at or after `(offset * multiplier) >> shift`
/// (32-bit arithmetic, wrapping around at `mask`). An empty cell has offset `u32::MAX`; at least half are empty.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EntryTable {
    pub multiplier: u32,
    pub shift: u32,
    pub mask: u32,
}

impl EntryTable {
    pub fn plan(entries: &[u64], lo: u64) -> (EntryTable, Vec<(u32, u32)>) {
        let bits = (2 * entries.len().max(1))
            .next_power_of_two()
            .trailing_zeros()
            .max(1);
        let t = EntryTable {
            multiplier: 0x9e37_79b1,
            shift: 32 - bits,
            mask: (1 << bits) - 1,
        };
        let mut cells = vec![(u32::MAX, 0u32); 1 << bits];
        for (k, e) in entries.iter().enumerate() {
            let off = (e - lo) as u32;
            let mut h = off.wrapping_mul(t.multiplier) >> t.shift;
            while cells[h as usize].0 != u32::MAX {
                h = (h + 1) & t.mask;
            }
            cells[h as usize] = (off, k as u32);
        }
        (t, cells)
    }
}

/// The entries that structured control flow makes necessary (the targets of the edges it cannot express) are added
/// to the unit: after this its entries are final.
pub fn settle_entries(unit: &mut Unit, is_terminal: &dyn Fn(&Instruction) -> bool) {
    let root = unit.blocks.len();
    loop {
        let mut succ: Vec<Vec<usize>> = (0..root)
            .map(|b| successors(unit, b, is_terminal))
            .collect();
        succ.push(unit.entries.iter().map(|e| unit.index[e]).collect());
        let shp = shape(&succ, root);
        let targets: Vec<u64> = shp.cut.iter().map(|&(_, t)| unit.blocks[t].start).collect();
        let mut grew = false;
        for t in targets {
            grew |= unit.add_entry(t);
        }
        if !grew {
            return;
        }
    }
}

pub struct Emitted {
    /// TRIAL S1: the function's body (the declaration of its locals, then its code) as the code section takes it;
    /// its branch hints (offset from the start of the body, value); its name; one more than the largest kind of
    /// glue function it calls (0: none). Bodies are put together into a module by `module`.
    pub body: Vec<u8>,
    /// the translation was cut short (the code grew past the bound): it is not to be used
    pub over: bool,
    pub hints: Vec<(u32, u8)>,
    pub name: String,
    pub glue_kinds: u32,
    /// bytes of the function body by category (`CATS`)
    pub cat_bytes: [u64; CATS.len()],
    pub calls: u32,
    pub interp_exits: u32,
}

/// The module of a unit: one function `f: () -> i32` (the status), importing the memory, the table of units and the
/// runtime functions. `cell` is the offset of the unit's verification word; `table` that of its entry table, if it
/// has indirect jumps. Entries may be added to the unit (targets of edges that go through the head).
#[allow(clippy::too_many_arguments)]
/// TRIAL (one stack check per activation). For a unit whose every change of rsp is by a constant: per instruction
/// address, rsp minus the function's rsp at its entry; the lowest and highest such offset the unit reaches
/// through rsp plus a constant (pushes, pops, calls, returns, `[rsp + disp]`); and how far below and above the
/// rsp of any of its entries those lie. None if rsp is changed otherwise, or the flow does not agree.
type StackPlan = (
    std::collections::HashMap<u64, i64>,
    i64,
    i64,
    i64,
    i64,
    std::collections::HashSet<(usize, u64)>,
);
fn stack_plan_why(
    unit: &Unit,
    is_terminal: &dyn Fn(&Instruction) -> bool,
) -> Result<StackPlan, (usize, String)> {
    use iced_x86::{Mnemonic as M, OpKind, Register};
    let n = unit.blocks.len();
    let mut at: Vec<Option<i64>> = vec![None; n];
    let mut offs = std::collections::HashMap::new();
    let (mut lo, mut hi) = (0i64, 8i64);
    let mut jumps_out: Option<i64> = None;
    let mut work = vec![*unit.index.get(&unit.entry).ok_or((0, String::new()))?];
    at[work[0]] = Some(0);
    // form M3: a way that reaches a block at another depth than the block was planned at does not refuse the unit:
    // it is an edge off the plan (taking it ends the unchecked mode for the activation). The way on after a call is
    // looked at last (after a call that never returns, what follows is reached at whatever depth).
    let mut off: std::collections::HashSet<(usize, u64)> = Default::default();
    let mut late: Vec<(usize, i64, usize)> = Vec::new();
    loop {
        loop {
            let b = match work.pop() {
                Some(b) => b,
                None => {
                    let Some((t, cur, from)) = late.pop() else {
                        break;
                    };
                    match at[t] {
                        None => {
                            at[t] = Some(cur);
                            t
                        }
                        Some(o) => {
                            if o != cur {
                                off.insert((from, unit.blocks[t].start));
                            }
                            continue;
                        }
                    }
                }
            };
            let mut cur = at[b].unwrap();
            let blk = &unit.blocks[b];
            let mut ended = false;
            for i in &blk.insns {
                offs.insert(i.ip(), cur);
                if is_terminal(i) {
                    ended = true;
                    break;
                }
                let mut span = |a: i64, b: i64| {
                    lo = lo.min(a);
                    hi = hi.max(b);
                };
                for k in 0..i.op_count() {
                    if i.op_kind(k) == OpKind::Memory
                        && i.memory_base() == Register::RSP
                        && i.memory_index() == Register::None
                    {
                        let d = i.memory_displacement64() as i64;
                        span(cur + d, cur + d + 16);
                    }
                }
                match i.mnemonic() {
                    M::Call => span(cur - 8, cur),
                    M::Ret => {
                        span(cur, cur + 8);
                        ended = true;
                        break;
                    }
                    M::Leave | M::Enter => return Err((1, format!("{i}"))),
                    m => {
                        let mut inc = i.stack_pointer_increment() as i64;
                        let to_rsp = i.op_count() > 0
                            && i.op_kind(0) == OpKind::Register
                            && i.op0_register().full_register() == Register::RSP;
                        if to_rsp
                            && i.op0_register() == Register::RSP
                            && matches!(m, M::Add | M::Sub)
                            && i.op_count() == 2
                            && matches!(
                                i.op_kind(1),
                                OpKind::Immediate8to64
                                    | OpKind::Immediate32to64
                                    | OpKind::Immediate8
                                    | OpKind::Immediate32
                            )
                        {
                            let v = i.immediate(1) as i64;
                            inc = if m == M::Add { v } else { -v };
                        }
                        let other_rsp = i.op_count() > 1
                            && i.op_kind(1) == OpKind::Register
                            && i.op1_register().full_register() == Register::RSP
                            && m == M::Xchg;
                        if other_rsp
                            || (to_rsp
                                && !(matches!(m, M::Add | M::Sub) && inc != 0)
                                && !matches!(m, M::Cmp | M::Test | M::Push))
                        {
                            return Err((2, format!("{i}")));
                        }
                        if inc < 0 {
                            span(cur + inc, cur);
                        } else {
                            span(cur, cur + inc);
                        }
                        cur += inc;
                    }
                }
            }
            if ended {
                continue;
            }
            let last = blk.insns.last().ok_or((0, String::new()))?;
            if matches!(last.flow_control(), FlowControl::IndirectBranch) {
                if jumps_out.is_some_and(|o| o != cur) {
                    return Err((3, String::new()));
                }
                jumps_out = Some(cur);
            }
            let after_call = matches!(
                last.flow_control(),
                FlowControl::Call | FlowControl::IndirectCall
            );
            for t in successors(unit, b, is_terminal) {
                if after_call {
                    late.push((t, cur, b));
                    continue;
                }
                match at[t] {
                    None => {
                        at[t] = Some(cur);
                        work.push(t);
                    }
                    Some(o) if o != cur => {
                        off.insert((b, unit.blocks[t].start));
                    }
                    _ => {}
                }
            }
        }
        // entries nothing leads to but an indirect jump: at the offset the indirect jumps of the unit leave with
        let mut more = false;
        for e in &unit.entries {
            let t = unit.index[e];
            if at[t].is_none() {
                at[t] = Some(jumps_out.ok_or((5, format!("{e:#x}")))?);
                work.push(t);
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    // (Measured 2026-11-16: giving a plan to the units where two ways reach a block at different depths, with the
    // unchecked mode ended on the later way's edge, made the second run 0.4 to 3.3 s longer in three pairs of three;
    // the evaluation loop is one of them. Such a unit has no plan.)
    if !off.is_empty() {
        return Err((4, String::new()));
    }
    let ent: Vec<i64> = unit
        .entries
        .iter()
        .map(|e| at[unit.index[e]].unwrap())
        .collect();
    let below = ent.iter().max().unwrap() - lo;
    let above = hi - ent.iter().min().unwrap();
    if below + above > 2048 || below < 0 || above <= 0 {
        return Err((6, format!("{below} {above}")));
    }
    Ok((offs, lo, hi, below, above, off))
}

/// form M3 (guard). For a unit that has a stack plan: per entry, whether it was planned at another depth of the stack
/// than the one the unit's indirect jumps leave with (every entry, if no such depth is known).
pub fn entries_off_plan(
    unit: &Unit,
    is_terminal: &dyn Fn(&Instruction) -> bool,
) -> Option<Vec<bool>> {
    let (offs, ..) = stack_plan_why(unit, is_terminal).ok()?;
    let mut out_at: Option<i64> = None;
    for b in &unit.blocks {
        let Some(l) = b.insns.last() else { continue };
        if !matches!(l.flow_control(), FlowControl::IndirectBranch)
            || b.insns
                .iter()
                .any(|i| is_terminal(i) || i.mnemonic() == iced_x86::Mnemonic::Ret)
        {
            continue;
        }
        if let Some(&o) = offs.get(&l.ip()) {
            out_at = Some(o);
        }
    }
    Some(
        unit.entries
            .iter()
            .map(|e| out_at.is_none() || offs.get(e).copied() != out_at)
            .collect(),
    )
}

/// TEMP: why units were not planned (0 no entry block, 1 leave/enter, 2 rsp written otherwise, 3 indirect jumps
/// disagree, 4 the flow disagrees, 5 an entry nothing leads to, 6 too large), and how many were (7).
pub static PLAN_WHY: [std::sync::atomic::AtomicU64; 8] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 8];
pub static PLAN_BIG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
fn stack_plan(unit: &Unit, is_terminal: &dyn Fn(&Instruction) -> bool) -> Option<StackPlan> {
    use std::sync::atomic::Ordering::Relaxed;
    match stack_plan_why(unit, is_terminal) {
        Ok(p) => {
            PLAN_WHY[7].fetch_add(1, Relaxed);
            if unit.insns > 3000 {
                PLAN_BIG.lock().unwrap().push(format!("planned {:#x} ({} insns, {} entries, of which off the plan {}; edges off the plan {}): below {} above {}", unit.entry, unit.insns, unit.entries.len(), entries_off_plan(unit, is_terminal).map_or(0, |v| v.iter().filter(|b| **b).count()), p.5.len(), p.3, p.4));
            }
            Some(p)
        }
        Err((k, what)) => {
            PLAN_WHY[k].fetch_add(1, Relaxed);
            if unit.insns > 3000 {
                PLAN_BIG.lock().unwrap().push(format!(
                    "NOT planned {:#x} ({} insns): reason {k} {what}",
                    unit.entry, unit.insns
                ));
            }
            None
        }
    }
}

/// TRIAL (one check per assignment of a base register): the up to `NB` registers the unit most often uses as the
/// base of `[register + constant]` (not rsp, no index, no segment), with the range of offsets it reaches so.
/// How many uses of a register as a base, in one stretch of a block where it is not written, make its one check
/// worth emitting.
const MIN_USES: usize = 2;
fn base_plan(
    unit: &Unit,
) -> (
    Vec<(usize, i64, i64, bool)>,
    std::collections::HashMap<u64, u8>,
) {
    use iced_x86::{InstructionInfoFactory, OpAccess, Register};
    let mut f = InstructionInfoFactory::new();
    let mut uses = [0u32; 16];
    let mut lo = [i64::MAX; 16];
    let mut hi = [i64::MIN; 16];
    let mut write = [false; 16];
    // per block: the stretches between writes of a register, with the instructions that use it as a base
    let mut stretches: Vec<(usize, Vec<u64>)> = Vec::new();
    for b in &unit.blocks {
        let mut open: [Vec<u64>; 16] = Default::default();
        for i in &b.insns {
            let info = f.info(i);
            if !i.is_string_instruction() {
                for m in info.used_memory() {
                    let r = m.base();
                    if !r.is_gpr64()
                        || r == Register::RSP
                        || m.index() != Register::None
                        || matches!(m.segment(), Register::FS | Register::GS)
                    {
                        continue;
                    }
                    let (r, d, size) = (
                        r.number(),
                        m.displacement() as i64,
                        m.memory_size().size() as i64,
                    );
                    if size == 0 || size > 8 || d < -512 || d + size > 1536 {
                        continue;
                    }
                    open[r].push(i.ip());
                }
            }
            let call = matches!(
                i.flow_control(),
                FlowControl::Call | FlowControl::IndirectCall
            );
            for r in 0..16 {
                let written = call
                    || info.used_registers().iter().any(|u| {
                        u.register().is_gpr()
                            && u.register().full_register().number() == r
                            && !matches!(
                                u.access(),
                                OpAccess::Read
                                    | OpAccess::CondRead
                                    | OpAccess::NoMemAccess
                                    | OpAccess::None
                            )
                    });
                if written && !open[r].is_empty() {
                    stretches.push((r, std::mem::take(&mut open[r])));
                }
            }
        }
        for r in 0..16 {
            if !open[r].is_empty() {
                stretches.push((r, std::mem::take(&mut open[r])));
            }
        }
    }
    stretches.retain(|s| s.1.len() >= MIN_USES);
    let ips: std::collections::HashMap<u64, &Instruction> = unit
        .blocks
        .iter()
        .flat_map(|b| b.insns.iter().map(|i| (i.ip(), i)))
        .collect();
    for (r, at) in &stretches {
        for ip in at {
            for m in f.info(ips[ip]).used_memory() {
                if m.base().is_gpr64() && m.base().number() == *r && m.index() == Register::None {
                    let (d, size) = (m.displacement() as i64, m.memory_size().size() as i64);
                    if size == 0 || size > 8 || d < -512 || d + size > 1536 {
                        continue;
                    }
                    uses[*r] += 1;
                    lo[*r] = lo[*r].min(d);
                    hi[*r] = hi[*r].max(d + size);
                    write[*r] |= !matches!(
                        m.access(),
                        OpAccess::Read | OpAccess::CondRead | OpAccess::NoMemAccess
                    );
                }
            }
        }
    }
    let mut order: Vec<usize> = (0..16).filter(|&r| uses[r] > 0).collect();
    order.sort_by_key(|&r| std::cmp::Reverse(uses[r]));
    order.truncate(NB);
    let mut allow = std::collections::HashMap::new();
    for (r, at) in &stretches {
        if let Some(k) = order.iter().position(|x| x == r) {
            for ip in at {
                *allow.entry(*ip).or_insert(0u8) |= 1 << k;
            }
        }
    }
    (
        order
            .into_iter()
            .map(|r| (r, lo[r], hi[r], write[r]))
            .collect(),
        allow,
    )
}

pub fn emit(
    unit: &mut Unit,
    is_terminal: &dyn Fn(&Instruction) -> bool,
    user: bool,
    slot: u32,
    tbase: u32,
    table: Option<EntryTable>,
    gotos: &[u64],
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(Op) -> u32,
    cbase: u64,
    cover: u64,
) -> Emitted {
    use wasm_encoder::Function;
    // the flow graph, with the head as one more node that leads to every entry; an edge that structured control
    // flow cannot express is taken through the head, so its target becomes an entry
    let root = unit.blocks.len();
    let (succ, shp) = loop {
        let mut succ: Vec<Vec<usize>> = (0..root)
            .map(|b| successors(unit, b, is_terminal))
            .collect();
        succ.push(unit.entries.iter().map(|e| unit.index[e]).collect());
        let mut shp = shape(&succ, root);
        let targets: Vec<u64> = shp.cut.iter().map(|&(_, t)| unit.blocks[t].start).collect();
        let mut grew = false;
        for t in targets {
            grew |= unit.add_entry(t);
        }
        if !grew {
            // the head is a loop (branched back to for another entry), and every entry is a place it branches to
            shp.loop_header[root] = true;
            for &t in &succ[root] {
                shp.merge[t] = true;
            }
            break (succ, shp);
        }
    };
    assert!(unit.entries.len() < 0xffff);
    let unit: &Unit = unit;
    let mut ins = entry_states(unit, &succ, &shp, root, is_terminal);
    if user {
        // TRIAL form M3, second cut: the guest's general registers are in locals only within a block (read from
        // the context block at their first use in it, written back at its end): between blocks no register value
        // is alive, so the machine registers are free for what lives through the whole activation (the stack
        // check's two values)
        // TRIAL form K1: the KEEP general registers the unit uses most stay in locals from block to block (they are
        // written back only where nothing may stay in a local: calls, exits, fault paths, entries); the others are
        // in locals within a block only, as form M3 cut it
        let kept = kept_registers(
            unit,
            is_terminal,
            if cbase == 0 { KEEP_MULTI } else { KEEP },
        );
        for s in ins.iter_mut() {
            s.0 &= FLAGS | kept;
            s.1 &= FLAGS | kept;
        }
    }
    let ins = ins;
    let em = Emitter {
        cover,
        over: false,
        tbase,
        glue_types: Vec::new(),
        local_at: Vec::new(),
        shared_used: Vec::new(),
        code: Vec::new(),
        cat_bytes: [0; CATS.len()],
        cat: 0,
        cat_mark: 0,
        state_cat: 2,
        hints: Vec::new(),
        tlb: TLB_OFF + user as u64 * TLB_BYTES,
        cbase,
        konst: false,
        known: None,
        valid: 0,
        dirty: 0,
        start_dirty: 0,
        redo_use: 0,
        redo_def: 0,
        frames: Vec::new(),
        n64: 0,
        n32: 0,
        nx: 0,
        unsupported: false,
        conditional: 0,
        locked: None,
        is_locked: false,
        last_w: None,
        cur_ip: 0,
        miss_tag: None,
        sp_plan: None,
        sp_off: Default::default(),
        sp_lo: 0,
        sp_hi: 0,
        sp_cur: None,
        sp_prov: Vec::new(),
        b_plan: Vec::new(),
        b_prov: Vec::new(),
        b_off: false,
        b_allow: Default::default(),
        b_val: 0,
        b_now: 0,
        b_saved: 0,
        b_ip: 0,
        has_store: false,
        slot_for,
        op_index,
        calls: 0,
        interp_exits: 0,
    };
    let plan = if user {
        stack_plan(unit, is_terminal)
    } else {
        None
    };
    let mut em = em;
    let mut window = None;
    if let Some((offs, lo, hi, below, above, off)) = plan {
        em.sp_off = off;
        em.sp_plan = Some(offs);
        em.sp_lo = lo;
        em.sp_hi = hi;
        window = Some((below, above));
    }
    if user {
        (em.b_plan, em.b_allow) = base_plan(unit);
    }
    let m1_in = if M1_COUNT {
        m1_avail_in(unit, &succ, root, is_terminal)
    } else {
        Vec::new()
    };
    let b_in = if em.b_plan.is_empty() {
        Vec::new()
    } else {
        b_val_in(unit, &succ, root, is_terminal, &em.b_plan, &em.b_allow)
    };
    let mut b = Body {
        b_in,
        m1_in,
        m1_avail: 0,
        m1_f: iced_x86::InstructionInfoFactory::new(),
        carry_in: false,
        edge_known: std::collections::HashMap::new(),
        em,
        unit,
        succ: &succ,
        shape: &shp,
        is_terminal,
        root,
        slot,
        tbase,
        table,
        calls: CALLS_OFF + user as u64 * CALLS_BYTES,
        ins: &ins,
        gotos,
    };

    // prologue: run only if verified in this mapping epoch, nothing asks for attention, and not nested too deep
    // (in each case the context is untouched and RIP in it is where to continue)
    let em = &mut b.em;
    let cell = CELLS_OFF + slot as u64 * CELL_BYTES;
    em.e(W::GlobalGet(0));
    em.e(W::LocalSet(L_CTX));
    em.ctx_addr();
    em.e(W::I32Load(ma(cell, 2)));
    em.ctx_load32(if user { ctx::EPOCH } else { ctx::EPOCH_K });
    em.e(W::I32Ne);
    // ... with its code where the caller says it is now
    em.ctx_addr();
    em.e(W::I64Load(ma(cell + 8, 3)));
    em.ctx_load64(ctx::DELTA);
    em.e(W::I64Ne);
    em.e(W::I32Or);
    em.ctx_load32(ctx::ATTN);
    em.e(W::I32Or);
    em.ctx_load32(ctx::DEPTH);
    em.e(W::I32Const(MAX_DEPTH));
    em.e(W::I32GeS);
    em.e(W::I32Or);
    em.hints.push((em.code.len() as u32, 0));
    em.e(W::If(BlockType::Empty));
    em.ctx_addr();
    em.e(W::I32Const(why::NOT_RUN as i32));
    em.e(W::I32Store(ma(ctx::WHY, 2)));
    em.e(W::I32Const(EXITED as i32));
    em.e(W::Return);
    em.e(W::End);
    // TRIAL form A1: past the first check only this vCPU runs the unit (a thread that compiles ahead has left above,
    // with a block of its own): from here the block is reached through the constant
    em.konst = em.cbase != 0;
    em.ctx_addr();
    em.ctx_load32(ctx::DEPTH);
    em.e(W::I32Const(1));
    em.e(W::I32Add);
    em.e(W::I32Store(ma(ctx::DEPTH, 2)));
    em.ctx_addr();
    em.e(W::I32Const(0));
    em.e(W::I32Store(ma(ctx::CALLT, 2)));
    em.ctx_load32(ctx::ENTRY);
    em.e(W::LocalSet(L_ENTRY));
    em.ctx_load64(ctx::DELTA);
    em.e(W::LocalSet(L_DELTA));
    // if the entry index is not one of this unit's: leave as we came (RIP in the context is where to continue)
    em.ctx_load64(ctx::RIP);
    em.e(W::LocalSet(L_RIP));
    em.e(W::I32Const(EXITED as i32));
    em.e(W::LocalSet(L_STATUS));
    em.ctx_addr();
    em.e(W::I32Const(why::NOT_RUN as i32));
    em.e(W::I32Store(ma(ctx::WHY, 2)));
    if let Some((below, above)) = window {
        // TRIAL: the one stack check of this activation. rsp (in the context: nothing is in the locals yet) minus
        // `below` and plus `above` bound every address the unit forms from rsp and a constant; if both ends are in
        // one page and that page is remembered as writable, its place is kept for the whole activation.
        let a = T64;
        let e = T32;
        em.ctx_load64(ctx::GPR + 32);
        em.e(W::I64Const(below));
        em.e(W::I64Sub);
        em.e(W::LocalTee(a));
        em.e(W::I64Const(!0xfff));
        em.e(W::I64And);
        em.e(W::LocalGet(a));
        em.e(W::I64Const(below + above - 1));
        em.e(W::I64Add);
        em.e(W::I64Const(!0xfff));
        em.e(W::I64And);
        em.e(W::I64Eq);
        em.e(W::LocalGet(a));
        em.e(W::I64Const(!0xfff));
        em.e(W::I64And);
        em.e(W::LocalGet(a));
        em.e(W::I32WrapI64);
        em.e(W::I32Const(12 - TLB_ENTRY_SHIFT as i32));
        em.e(W::I32ShrU);
        em.e(W::I32Const(((TLB_SIZE as i32) - 1) << TLB_ENTRY_SHIFT));
        em.e(W::I32And);
        let c = em.ctx_plus();
        em.e(W::LocalTee(e));
        em.e(W::I64Load(ma(c + em.tlb + 8, 3)));
        em.e(W::I64Eq);
        em.e(W::I32And);
        em.e(W::If(BlockType::Empty));
        em.e(W::LocalGet(e));
        em.e(W::I64Load(ma(c + em.tlb + 16, 3)));
        em.e(W::LocalSet(L_SDELTA));
        em.e(W::I32Const(1));
        em.e(W::LocalSet(L_SOK));
        em.count(672);
        em.e(W::Else);
        em.count(680);
        em.e(W::End);
    } else if user {
        em.count(688);
    }
    em.open(W::Block(BlockType::Empty), Frame::Exit);
    b.tree(root);
    let em = &mut b.em;
    em.e(W::Unreachable);
    em.close();
    // epilogue (every exit has stored what was written)
    em.ctx_addr();
    em.e(W::LocalGet(L_RIP));
    em.e(W::I64Store(ma(ctx::RIP, 3)));
    em.ctx_addr();
    em.ctx_load32(ctx::DEPTH);
    em.e(W::I32Const(1));
    em.e(W::I32Sub);
    em.e(W::I32Store(ma(ctx::DEPTH, 2)));
    em.e(W::LocalGet(L_STATUS));
    em.e(W::End);

    use ValType::{I32, I64};
    // TRIAL L1: only the locals the unit's code names are declared (V8's first tier keeps a record of every local
    // at every join of control flow, and clears the stack slots of all of them when the function is entered). The
    // code was written with the fixed numbering below; the bytes that name a local are renumbered here.
    // (places in the guest's memory are 64-bit: `L_SDELTA` and each planned base's place, `L_ROK + 2k + 1`)
    let all: [(u32, ValType); 13] = [
        (16, I64),
        (2, I32),
        (4, I64),
        (3, I32),
        (1, I64),
        (N64, I64),
        (N32, I32),
        (NX, ValType::V128),
        (3, I32),
        (1, I64),
        (1, I32),
        (1, I64),
        (1, I32),
    ];
    let mut kinds: Vec<ValType> = all
        .iter()
        .flat_map(|&(n, t)| std::iter::repeat_n(t, n as usize))
        .collect();
    for _ in 0..NB {
        kinds.extend([I32, I64]);
    }
    kinds.push(I64);
    assert!(kinds.len() < 128);
    let mut used = [false; 128];
    for &p in &b.em.local_at {
        used[b.em.code[p as usize] as usize] = true;
    }
    let mut renumbered = [0u8; 128];
    let mut declared: Vec<(u32, ValType)> = Vec::new();
    let mut next = 0u8;
    for t in [I64, I32, ValType::V128] {
        let first = next;
        for (l, k) in kinds.iter().enumerate() {
            if used[l] && *k == t {
                renumbered[l] = next;
                next += 1;
            }
        }
        if next > first {
            declared.push(((next - first) as u32, t));
        }
    }
    for &p in &b.em.local_at {
        let old = b.em.code[p as usize];
        b.em.code[p as usize] = renumbered[old as usize];
    }
    L1_LOCALS[0].fetch_add(next as u64, std::sync::atomic::Ordering::Relaxed);
    L1_LOCALS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut f = Function::new(declared);
    // hint offsets count from the start of the body, the declaration of the locals included
    let locals_len = f.byte_len() as u32;
    let hints: Vec<(u32, u8)> =
        b.em.hints
            .iter()
            .map(|&(at, v)| (locals_len + at, v))
            .collect();
    f.raw(b.em.code.iter().copied());
    b.em.cat_begin(0);
    Emitted {
        body: f.into_raw_body(),
        over: b.em.over,
        hints,
        // the function is named after the guest address of the unit's entry (as translated): V8 passes the name on
        // to profilers, which is how a sample in translated code is traced back to the guest's function
        name: format!("g{:x}", unit.entry),
        glue_kinds: b.em.glue_types.iter().map(|k| k + 1).max().unwrap_or(0),
        cat_bytes: b.em.cat_bytes,
        calls: b.em.calls,
        interp_exits: b.em.interp_exits,
    }
}

/// TRIAL S1. The module of some units: their functions `f0`, `f1`, ...: each `() -> i32` (the status), importing the
/// memory, the table of units and the runtime functions. (One module costs the host a fixed time to make, whatever
/// is in it: measured 2026-11-17, about 124 microseconds a module besides 3.8 microseconds per KiB.)
pub fn module(fns: &[&Emitted], shared_memory: bool) -> Vec<u8> {
    use ValType::{I32, I64};
    use wasm_encoder::{
        CodeSection, EntityType, ExportKind, ExportSection, FunctionSection, ImportSection,
        MemoryType, Module, RefType, TableType, TypeSection,
    };
    let mut types = TypeSection::new();
    types.ty().function([], [I32]);
    let sigs: [(&[ValType], &[ValType]); 11] = [
        (&[I64, I32], &[I64]),
        (&[I64, I32, I64], &[]),
        (&[I64], &[]),
        (&[I64], &[]),
        (&[I32, I32, I64, I64, I64, I64], &[I64]),
        (&[I32, I64, I64, I64, I32], &[I64]),
        (&[I64, I64, I32], &[I64]),
        (&[I64], &[I32]),
        (&[I32], &[]),
        (&[I32, I64, I64], &[I64]),
        (&[I64, I32, I64, I64], &[I32]),
    ];
    for (p, r) in sigs {
        types.ty().function(p.iter().copied(), r.iter().copied());
    }
    // TRIAL E2 / S1: the types of the glue functions, by kind, up to the largest kind one of the functions calls
    for k in 0..fns.iter().map(|f| f.glue_kinds).max().unwrap_or(0) {
        let (p, r) = glue_type(k);
        types.ty().function(p, r);
    }
    let mut imports = ImportSection::new();
    imports.import(
        "env",
        "memory",
        EntityType::Memory(MemoryType {
            minimum: 1,
            maximum: if shared_memory { Some(65536) } else { None },
            memory64: false,
            shared: shared_memory,
            page_size_log2: None,
        }),
    );
    // the guest's memory (memory 1, 64-bit: design/memory-ja.md 0.2)
    imports.import(
        "env",
        "guest",
        EntityType::Memory(MemoryType {
            minimum: 1,
            maximum: Some(GUEST_MAX_PAGES),
            memory64: true,
            shared: shared_memory,
            page_size_log2: None,
        }),
    );
    imports.import(
        "env",
        "table",
        EntityType::Table(TableType {
            element_type: RefType::FUNCREF,
            minimum: 1,
            maximum: None,
            table64: false,
            shared: false,
        }),
    );
    // where the block of the vCPU that runs this instance is
    imports.import(
        "env",
        "ctx",
        EntityType::Global(wasm_encoder::GlobalType {
            val_type: I32,
            mutable: false,
            shared: false,
        }),
    );
    for (k, (name, _, _)) in RT_IMPORTS.iter().enumerate() {
        imports.import("rt", name, EntityType::Function(1 + k as u32));
    }
    let first = RT_IMPORTS.len() as u32;
    let mut functions = FunctionSection::new();
    let mut exports = ExportSection::new();
    let mut hints = wasm_encoder::BranchHints::new();
    let mut code = CodeSection::new();
    let mut fnames = wasm_encoder::NameMap::new();
    for (k, f) in fns.iter().enumerate() {
        let index = first + k as u32;
        functions.function(0);
        exports.export(&format!("f{k}"), ExportKind::Func, index);
        hints.function_hints(
            index,
            f.hints.iter().map(|&(at, v)| wasm_encoder::BranchHint {
                branch_func_offset: at,
                branch_hint_value: v as u32,
            }),
        );
        code.raw(&f.body);
        fnames.append(index, &f.name);
    }
    let mut m = Module::new();
    m.section(&types)
        .section(&imports)
        .section(&functions)
        .section(&exports)
        .section(&hints)
        .section(&code);
    let mut names = wasm_encoder::NameSection::new();
    names.functions(&fnames);
    m.section(&names);
    m.finish()
}

/// TRIAL L1 (count): locals declared over all translations, and the translations.
pub static L1_LOCALS: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// TRIAL E2 (count): misses emitted through the glue; misses that check for the exception themselves (too many
/// registers unwritten).
pub static E2_SITES: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// In a unit's module, the types of the glue functions it calls come after its own and the imports'.
const FIRST_GLUE_TYPE: u32 = 12;

/// The glue function for a load or a store that passes the flags record or not, and `n` general registers.
fn glue_kind(store: bool, flags: bool, n: u32) -> u32 {
    store as u32 * 18 + flags as u32 * 9 + n
}

/// Its type: the callee's own arguments (address, size and kind; for a store, the value), the mask of the general
/// registers passed, the address of the instruction, the six words of the flags record if passed, the registers
/// in the order of their numbers. A load returns the value.
fn glue_type(kind: u32) -> (Vec<ValType>, Vec<ValType>) {
    use ValType::{I32, I64};
    let (store, flags, n) = (kind >= 18, kind % 18 >= 9, kind % 9);
    let mut p = vec![I64, I32];
    if store {
        p.push(I64);
    }
    p.extend([I32, I64]);
    if flags {
        p.extend([I32, I32, I64, I64, I64, I64]);
    }
    p.extend(std::iter::repeat_n(I64, n as usize));
    (p, if store { vec![] } else { vec![I64] })
}

/// TRIAL E2. The modules of the glue, each with the slot its function `f` goes into (in every vCPU's table).
///
/// - At `GLUE_BASE`: `f: () -> i32` calls the function at the table index in the context's `ENTER` word and
///   returns what it returns; if something is thrown out of it, it returns `EXITED` (the context block is then
///   as the thrower left it).
/// - After it, by kind: what translated code calls when the inline check of a load or a store misses. It calls
///   the runtime's `load` / `store`; if that raised an exception, it writes the values it was passed to the
///   context block (what the unit had not written yet), with the address of the instruction and the reason, and
///   throws. The frames of the units between it and the catching function are dropped: every unit below the one
///   that faulted wrote its state before it called.
pub fn glue_modules(shared_memory: bool) -> Vec<(u32, Vec<u8>)> {
    use ValType::{I32, I64};
    use wasm_encoder::{
        Catch, CodeSection, EntityType, ExportKind, ExportSection, Function, FunctionSection,
        ImportSection, MemoryType, Module, RefType, TableType, TagKind, TagSection, TagType,
        TypeSection,
    };
    // the types and the imports every unit's module has, in the same order (a host may give them by position)
    let header = || {
        let mut types = TypeSection::new();
        types.ty().function([], [I32]);
        let sigs: [(&[ValType], &[ValType]); 11] = [
            (&[I64, I32], &[I64]),
            (&[I64, I32, I64], &[]),
            (&[I64], &[]),
            (&[I64], &[]),
            (&[I32, I32, I64, I64, I64, I64], &[I64]),
            (&[I32, I64, I64, I64, I32], &[I64]),
            (&[I64, I64, I32], &[I64]),
            (&[I64], &[I32]),
            (&[I32], &[]),
            (&[I32, I64, I64], &[I64]),
            (&[I64, I32, I64, I64], &[I32]),
        ];
        for (p, r) in sigs {
            types.ty().function(p.iter().copied(), r.iter().copied());
        }
        let mut imports = ImportSection::new();
        imports.import(
            "env",
            "memory",
            EntityType::Memory(MemoryType {
                minimum: 1,
                maximum: if shared_memory { Some(65536) } else { None },
                memory64: false,
                shared: shared_memory,
                page_size_log2: None,
            }),
        );
        // the guest's memory (memory 1, 64-bit: design/memory-ja.md 0.2)
        imports.import(
            "env",
            "guest",
            EntityType::Memory(MemoryType {
                minimum: 1,
                maximum: Some(GUEST_MAX_PAGES),
                memory64: true,
                shared: shared_memory,
                page_size_log2: None,
            }),
        );
        imports.import(
            "env",
            "table",
            EntityType::Table(TableType {
                element_type: RefType::FUNCREF,
                minimum: 1,
                maximum: None,
                table64: false,
                shared: false,
            }),
        );
        imports.import(
            "env",
            "ctx",
            EntityType::Global(wasm_encoder::GlobalType {
                val_type: I32,
                mutable: false,
                shared: false,
            }),
        );
        for (k, (name, _, _)) in RT_IMPORTS.iter().enumerate() {
            imports.import("rt", name, EntityType::Function(1 + k as u32));
        }
        (types, imports)
    };
    let own = RT_IMPORTS.len() as u32;
    let mut out = Vec::new();

    // the function that calls a unit and catches
    {
        let (types, imports) = header();
        let mut functions = FunctionSection::new();
        functions.function(0);
        let mut exports = ExportSection::new();
        exports.export("f", ExportKind::Func, own);
        let mut f = Function::new([]);
        f.instruction(&W::Block(BlockType::Empty));
        f.instruction(&W::TryTable(
            BlockType::Result(I32),
            vec![Catch::All { label: 0 }].into(),
        ));
        f.instruction(&W::GlobalGet(0));
        f.instruction(&W::I32Load(ma(ctx::ENTER, 2)));
        f.instruction(&W::CallIndirect {
            type_index: 0,
            table_index: 0,
        });
        f.instruction(&W::End);
        f.instruction(&W::Return);
        f.instruction(&W::End);
        f.instruction(&W::I32Const(EXITED as i32));
        f.instruction(&W::End);
        let mut code = CodeSection::new();
        code.function(&f);
        let mut m = Module::new();
        m.section(&types)
            .section(&imports)
            .section(&functions)
            .section(&exports)
            .section(&code);
        out.push((GLUE_BASE as u32, m.finish()));
    }

    for kind in 0..36u32 {
        let (store, flags, n) = (kind >= 18, kind % 18 >= 9, kind % 9);
        if n > GLUE_REGS {
            continue;
        }
        let (mut types, imports) = header();
        let (p, r) = glue_type(kind);
        let params = p.len() as u32;
        types.ty().function(p, r);
        types.ty().function([], []);
        let mut functions = FunctionSection::new();
        functions.function(FIRST_GLUE_TYPE);
        let mut tags = TagSection::new();
        tags.tag(TagType {
            kind: TagKind::Exception,
            func_type_idx: FIRST_GLUE_TYPE + 1,
        });
        let mut exports = ExportSection::new();
        exports.export("f", ExportKind::Func, own);
        // the parameters: (address, size[, value], mask, instruction, [flags record], registers); one local more
        let mask = if store { 3 } else { 2 };
        let rip = mask + 1;
        let fl = rip + 1;
        let regs = fl + if flags { 6 } else { 0 };
        let extra = params;
        let mut f = Function::new([(1, if store { I32 } else { I64 })]);
        // (`exc`: the local with what the runtime left in EXC, 1 an exception, else the store that was not made;
        // `u32::MAX`: an exception)
        let state_and_throw = |f: &mut Function, exc: u32| {
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::LocalGet(rip));
            f.instruction(&W::I64Store(ma(ctx::RIP, 3)));
            f.instruction(&W::GlobalGet(0));
            if exc == u32::MAX {
                f.instruction(&W::I32Const(why::EXCEPTION as i32));
            } else {
                f.instruction(&W::I32Const(why::REFERENCE as i32));
                f.instruction(&W::I32Const(why::EXCEPTION as i32));
                f.instruction(&W::LocalGet(exc));
                f.instruction(&W::I32Const(1));
                f.instruction(&W::I32Ne);
                f.instruction(&W::Select);
            }
            f.instruction(&W::I32Store(ma(ctx::WHY, 2)));
            if flags {
                for (k, off) in [ctx::FK, ctx::FSZ].into_iter().enumerate() {
                    f.instruction(&W::GlobalGet(0));
                    f.instruction(&W::LocalGet(fl + k as u32));
                    f.instruction(&W::I32Store(ma(off, 2)));
                }
                for (k, off) in [ctx::FA, ctx::FB, ctx::FR, ctx::FX].into_iter().enumerate() {
                    f.instruction(&W::GlobalGet(0));
                    f.instruction(&W::LocalGet(fl + 2 + k as u32));
                    f.instruction(&W::I64Store(ma(off, 3)));
                }
            }
            for j in 0..n {
                // the lowest register of the mask gets the next value
                f.instruction(&W::GlobalGet(0));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::I32Ctz);
                f.instruction(&W::I32Const(3));
                f.instruction(&W::I32Shl);
                f.instruction(&W::I32Add);
                f.instruction(&W::LocalGet(regs + j));
                f.instruction(&W::I64Store(ma(ctx::GPR, 3)));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::I32Const(1));
                f.instruction(&W::I32Sub);
                f.instruction(&W::I32And);
                f.instruction(&W::LocalSet(mask));
            }
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I64Load(ma(ctx::THROWN, 3)));
            f.instruction(&W::I64Const(1));
            f.instruction(&W::I64Add);
            f.instruction(&W::I64Store(ma(ctx::THROWN, 3)));
            f.instruction(&W::Throw(0));
        };
        f.instruction(&W::LocalGet(0));
        f.instruction(&W::LocalGet(1));
        if store {
            // (translated code is not to be written: see `ctx::NOWRITE`)
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Store(ma(ctx::NOWRITE, 2)));
            f.instruction(&W::LocalGet(2));
            f.instruction(&W::Call(F_STORE));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(0));
            f.instruction(&W::I32Store(ma(ctx::NOWRITE, 2)));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Load(ma(ctx::EXC, 2)));
            f.instruction(&W::LocalTee(extra));
            f.instruction(&W::If(BlockType::Empty));
            f.instruction(&W::LocalGet(extra));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Ne);
            f.instruction(&W::If(BlockType::Empty));
            // the store would have changed translated code: the reference runs the instruction
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(0));
            f.instruction(&W::I32Store(ma(ctx::EXC, 2)));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Store(ma(ctx::STEP, 2)));
            f.instruction(&W::End);
            state_and_throw(&mut f, extra);
            f.instruction(&W::End);
        } else {
            f.instruction(&W::Call(F_LOAD));
            f.instruction(&W::LocalSet(extra));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Load(ma(ctx::EXC, 2)));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Eq);
            f.instruction(&W::If(BlockType::Empty));
            state_and_throw(&mut f, u32::MAX);
            f.instruction(&W::End);
            f.instruction(&W::LocalGet(extra));
        }
        f.instruction(&W::End);
        let mut code = CodeSection::new();
        code.function(&f);
        let mut m = Module::new();
        m.section(&types)
            .section(&imports)
            .section(&functions)
            .section(&tags)
            .section(&exports)
            .section(&code);
        out.push((GLUE_BASE as u32 + 1 + kind, m.finish()));
    }
    out
}

/// The module of the function an empty slot holds: `f: () -> i32`, returning `EXITED` (the caller has put the
/// target in the context's RIP, so the dispatcher continues there).
pub fn stub_module() -> Vec<u8> {
    use wasm_encoder::{
        CodeSection, ExportKind, ExportSection, Function, FunctionSection, Module, TypeSection,
    };
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    let mut f = Function::new([]);
    f.instruction(&W::I32Const(EXITED as i32));
    f.instruction(&W::End);
    let mut code = CodeSection::new();
    code.function(&f);
    let mut m = Module::new();
    m.section(&types)
        .section(&functions)
        .section(&exports)
        .section(&code);
    m.finish()
}
