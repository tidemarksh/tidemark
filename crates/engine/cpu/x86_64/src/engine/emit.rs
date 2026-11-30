//! A unit as a wasm function.
//!
//! The guest's general registers and the record of the last flag-setting operation live in wasm locals for the
//! whole activation of the unit. They are written to the context block only where someone else must see them: at
//! a call to another unit (the callee reads and writes the context) and when the unit leaves. Control flow inside
//! the unit is structured wasm control flow; there is no dispatch loop.

use iced_x86::{FlowControl, Instruction};
use wasm_encoder::{BlockType, Instruction as W, MemArg, ValType};

use super::rt::RT_IMPORTS;
use super::rt::{
    GLUE_BASE, GLUE_REGS, Op, TLB_BYTES, TLB_ENTRY_SHIFT, TLB_OFF, TLB_SIZE, ctx, step, why,
};
use super::unit::{Unit, X64};
use super::is_terminal;
use tm_engine::unit::successors;
use tm_engine::shape::EntryTable;
use crate::arch::rflags;
use crate::flags::FlagKind;
use crate::ops::{Bin, Cmp, Cond, FOp, Flow, Helper, Ops, RepCond, Un, VImm, VOp};
use crate::sem;
use tm_engine::emit::{Base, Places};
use tm_engine::flow::{Effect, Flow as CFlow, Frame, Locals, Lowered, Lowering, Placement, TB, TV};
pub use tm_engine::flow::Emitted;
use tm_engine::host::EXITED;
use tm_engine::wasm::{Memories, Sink, ga};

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
const L_SOK: u32 = L_ENTRY + 4;
const L_SDELTA: u32 = L_ENTRY + 5;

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
// (6, "mulhi": the high half of a product is computed inline)
const F_SLOT: u32 = 7;
const F_VOP: u32 = 8;
const F_FOP: u32 = 9;
const F_CAS: u32 = 10;
const F_CAS16: u32 = 11;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TX_(u32);

pub struct Emitter<'a> {
    /// the code, the blocks, the temporaries, and the primitives every instruction set's emitter shares
    base: Base,
    /// The table index of slot 0
    tbase: u32,
    /// offset, in the vCPU's block, of the table of remembered translations for this unit's privilege level
    tlb: u64,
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
    /// depth of conditional parts (if_then, rep_loop) of the instruction being translated
    conditional: u32,
    /// the instruction being translated is locked (LOCK prefix, XCHG with memory): the frame of its retry loop,
    /// and (address, size, value) of what it read, once it has read
    locked: Option<(usize, Option<(TV, u32, TV)>)>,
    is_locked: bool,
    /// the load-for-write of the instruction being translated: (address, size, local of the entry, local that
    /// is 1 if the entry covered it)
    last_w: Option<(TV, u32, u32, u32)>,
    /// The local holding the tag the last check read
    miss_tag: Option<u32>,
    /// Per instruction address, rsp minus the function's rsp at its entry (None: the unit is not planned)
    sp_plan: Option<std::collections::HashMap<u64, i64>>,
    /// The edges (from block, to address) that arrive at another depth of the stack than planned
    sp_off: std::collections::HashSet<(usize, u64)>,
    /// the offsets (from the function's rsp at entry) the activation's one check covers
    sp_lo: i64,
    sp_hi: i64,
    /// rsp's offset where code is being emitted
    sp_cur: Option<i64>,
    /// temporaries that are rsp-at-entry plus a known offset
    sp_prov: Vec<(u32, i64)>,
    /// how far below and above the rsp of any entry the planned offsets lie (the prologue's one check)
    sp_window: Option<(i64, i64)>,
    slot_for: &'a mut dyn FnMut(u64) -> Option<(u32, u64)>,
    /// the index of an operation in the runtime's list
    op_index: &'a mut dyn FnMut(Op) -> u32,
}

fn ma(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        memory_index: 0,
    }
}

impl std::ops::Deref for Emitter<'_> {
    type Target = Base;
    fn deref(&self) -> &Base {
        &self.base
    }
}

impl std::ops::DerefMut for Emitter<'_> {
    fn deref_mut(&mut self) -> &mut Base {
        &mut self.base
    }
}

impl Sink for Emitter<'_> {
    fn e(&mut self, i: W) {
        self.base.e(i);
    }
    fn at(&self) -> u32 {
        self.base.code.len() as u32
    }
    fn hint(&mut self, likely: u32) {
        self.base.hints.push((self.base.code.len() as u32, likely as u8));
    }
}

impl<'a> Emitter<'a> {
    /// The inline check of a load or a store missed, and the callee's own arguments are on the stack:
    /// pass along what is not yet in the context block (which registers, the flags record) and where the instruction
    /// is, and call the glue function for that many values. If the access raises an exception, the glue writes
    /// those values to the context block and throws: nothing here checks for it, and no exit is emitted. A store
    /// that would change translated code is not made: the glue throws in the same way, and the reference runs
    /// the instruction.
    /// False: more registers are unwritten than the glue takes (nothing was emitted).
    fn glue_call(&mut self, store: bool) -> bool {
        // The tag read by the check, used here (a word nobody reads) so that V8 reads it once
        if let Some(t) = self.miss_tag.take() {
            self.ctx_addr();
            self.e(W::LocalGet(t));
            self.e(W::I64Store(ma(1016, 3)));
        }
        let regs = self.dirty & 0xffff;
        let n = regs.count_ones();
        if n > GLUE_REGS {
            return false;
        }
        let flags = self.dirty & FLAGS != 0;
        self.e(W::I32Const(regs as i32));
        let at = self.cur_ip;
        self.push(TV::A(at));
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
        // The index of a glue function's type is the same in every module (FIRST_GLUE_TYPE + its kind),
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
        true
    }
    /// Load these locals from the context block.
    fn load_bits(&mut self, bits: u32) {
        self.load_bits_inner(bits)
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
        self.store_bits_inner(bits)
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
        self.store_bits(self.dirty);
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
    /// The arithmetic flags of the recorded operation, as an i64 on the stack.
    fn flags_value(&mut self) {
        self.need(FLAGS);
        // When the kind of the record is known here, the flags are computed here (as the runtime's
        // `materialize` does); before, every such read called the runtime (32 million calls a run: rotates, bit
        // tests and CLC/STC that keep the other flags, LAHF, conditions and carries the inline forms do not cover)
        if let Some((k, size)) = if self.conditional == 0 {
            self.known
        } else {
            None
        } && matches!(size, 1 | 2 | 4 | 8)
            && self.flags_inline(k, size)
        {
            return;
        }
        for l in [L_FK, L_FSZ, L_FA, L_FB, L_FR, L_FX] {
            self.e(W::LocalGet(l));
        }
        self.e(W::Call(F_FLAGS));
    }
    /// `materialize` of a record of a kind known here, as an i64 on the stack. False: not this kind.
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
        // The tag is kept in a local that the miss path uses too; a tag used only by the compare is
        // read twice by V8 (into a register, and again as the compare's memory operand: V-20)
        let tag = self.t64();
        self.e(W::LocalTee(tag));
        self.miss_tag = Some(tag);
        self.e(W::I64Eq);
        e
    }
    /// Where `addr` is in the guest's memory (memory 1), for the entry in local `e`: the address plus the page's
    /// difference.
    fn tlb_address(&mut self, addr: TV, e: u32) {
        self.push(addr);
        self.e(W::LocalGet(e));
        self.e(W::I64Load(ma(self.cb() + self.tlb + 16, 3)));
        self.e(W::I64Add);
        // (a 32-bit guest memory takes an i32 address)
        if !self.guest64 {
            self.e(W::I32WrapI64);
        }
    }
    /// The entry index in local `l` was read from the unit's table for a jump inside the unit; its
    /// top bit says that the entry was planned at another depth of the stack than the one the unit's indirect jumps
    /// leave with: then what the plan says about the stack no longer holds for this activation. The bit is taken off.
    fn off_plan(&mut self, l: u32) {
        self.e(W::LocalGet(l));
        self.e(W::I32Const(0));
        self.e(W::I32LtS);
        self.e(W::If(BlockType::Empty));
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
    /// Whether the access is inside what the activation's one stack check covers: then it is made
    /// without a look-up, at the address plus `L_SDELTA` when `L_SOK` is 1.
    fn direct(&self, addr: TV, size: u32) -> bool {
        !self.is_locked
            && self
                .sp_of(addr)
                .is_some_and(|o| o >= self.sp_lo && o + size as i64 <= self.sp_hi)
    }
    /// Where a direct access is in the guest's memory: the address plus the stack page's difference.
    fn direct_address(&mut self, addr: TV) {
        self.push(addr);
        self.e(W::LocalGet(L_SDELTA));
        self.e(W::I64Add);
        // (a 32-bit guest memory takes an i32 address)
        if !self.guest64 {
            self.e(W::I32WrapI64);
        }
    }
    fn load_inline(&mut self, addr: TV, size: u32, for_write: bool) -> TV {
        self.load_inline_inner(addr, size, for_write)
    }
    fn load_inline_inner(&mut self, addr: TV, size: u32, for_write: bool) -> TV {
        if self.direct(addr, size) {
            let v = self.t64();
            self.e(W::LocalGet(L_SOK));
            self.open_if(true);
            self.direct_address(addr);
            self.e(match size {
                1 => W::I64Load8U(ga(0, 0)),
                2 => W::I64Load16U(ga(0, 0)),
                4 => W::I64Load32U(ga(0, 0)),
                _ => W::I64Load(ga(0, 0)),
            });
            self.e(W::LocalSet(v));
            self.e(W::Else);
            let prov = std::mem::take(&mut self.sp_prov);
            let w = self.load_inline_inner(addr, size, for_write);
            self.sp_prov = prov;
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
            // A + b: CF (r < a), CF or ZF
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
                // The high half of the product from four 32 x 32 products (24 million runtime calls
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
        if self.direct(addr, size) {
            self.e(W::LocalGet(L_SOK));
            self.open_if(true);
            self.direct_address(addr);
            self.push(v);
            self.e(match size {
                1 => W::I64Store8(ga(0, 0)),
                2 => W::I64Store16(ga(0, 0)),
                4 => W::I64Store32(ga(0, 0)),
                _ => W::I64Store(ga(0, 0)),
            });
            self.e(W::Else);
            let prov = std::mem::take(&mut self.sp_prov);
            self.last_w = None;
            self.store(addr, size, v);
            self.sp_prov = prov;
            self.close();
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
    }
    fn load128(&mut self, addr: TV) -> TX_ {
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
        TX_(t)
    }
    fn store128(&mut self, addr: TV, v: TX_) {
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
                    // (an addition or subtraction of 1 or 2 bytes too, when it is known here)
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
        let mut seq = Vec::new();
        if super::simd::vop_inline(op, a.0, b.0, &mut seq) {
            for i in seq {
                self.e(i);
            }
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
        // (the operands in locals: the inlined forms read them more than once)
        let local = |em: &mut Self, v: TV| match v {
            TV::L(l) => l,
            v => {
                em.push(v);
                let TV::L(l) = em.set64() else { unreachable!() };
                l
            }
        };
        let (la, lb) = (local(self, a), local(self, b));
        let mut seq = Vec::new();
        if super::simd::fop_inline(op, la, lb, &mut seq) {
            for i in seq {
                self.e(i);
            }
            return self.set64();
        }
        let (a, b) = (TV::L(la), TV::L(lb));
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
        if h == Helper::Cmpxchg16 {
            for a in &args[..5] {
                self.push(*a);
            }
            self.e(W::Call(F_CAS16));
            let v = self.set64();
            self.after_rt();
            return v;
        }
        let k = match h {
            Helper::DivU => 0,
            Helper::DivRemU => 1,
            Helper::DivS => 2,
            Helper::DivRemS => 3,
            Helper::Cpuid | Helper::Rdtsc | Helper::PcmpEStr | Helper::Cmpxchg16 => {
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

impl Lowering for Emitter<'_> {
    type Insns = X64;
    type Known = Option<(FlagKind, u32)>;
    const LOCALS: Locals = Locals {
        ctx: L_CTX,
        entry: L_ENTRY,
        delta: L_DELTA,
        pc: L_RIP,
        status: L_STATUS,
        leave: L_LEAVE,
        e: L_E,
        why: L_WHY,
    };
    const PC: u64 = ctx::RIP;
    const F_SLOT: u32 = F_SLOT;
    const ALL: u64 = ALL as u64;
    /// the general registers
    const KEEPABLE: u64 = 0xffff;
    /// (places in the guest's memory are 64-bit: `L_SDELTA`)
    const LOCAL_KINDS: &'static [(u32, ValType)] = &[
        (16, ValType::I64),
        (2, ValType::I32),
        (4, ValType::I64),
        (3, ValType::I32),
        (1, ValType::I64),
        (N64, ValType::I64),
        (N32, ValType::I32),
        (NX, ValType::V128),
        (3, ValType::I32),
        (1, ValType::I64),
        (1, ValType::I32),
        (1, ValType::I64),
    ];

    fn insns(&self) -> &X64 {
        &X64
    }
    fn terminal(&self, _at: u64, i: &Instruction) -> bool {
        is_terminal(i)
    }
    /// (a system call and its return change privilege: the dispatcher runs them itself)
    fn reference_kind(&self, _at: u64, i: &Instruction) -> u32 {
        match i.mnemonic() {
            iced_x86::Mnemonic::Syscall if i.len() == 2 => step::SYSCALL,
            iced_x86::Mnemonic::Sysretq => step::SYSRET,
            _ => step::REFERENCE,
        }
    }
    fn effect(&self, _at: u64, i: &Instruction) -> Effect {
        use crate::probe::{FlowKind, probe};
        let (flow, info) = probe(i);
        let f = |on: bool| if on { FLAGS } else { 0 };
        let def = (info.gpr_def | info.gpr_cdef) as u32 | f(info.flags_kill || info.flags_cond_write);
        let used = info.gpr_use as u32 | f(info.flags_use || info.flags_merge || info.flags_cond_write);
        Effect {
            touched: (used | def) as u64,
            defs: def as u64,
            resets: matches!(flow, FlowKind::Call(_) | FlowKind::CallInd),
        }
    }
    fn lower(&mut self, here: u64, i: Instruction, after: Option<&Instruction>) -> Lowered {
        let i = &i;
        // The time-stamp counter is read through the runtime; the unit is not left
        if matches!(
            i.mnemonic(),
            iced_x86::Mnemonic::Rdtsc | iced_x86::Mnemonic::Rdtscp
        ) {
            self.n64 = 0;
            self.n32 = 0;
            self.cur_ip = here;
            self.e(W::I32Const(-1));
            self.e(W::I64Const(0));
            self.e(W::I64Const(0));
            self.e(W::Call(F_FOP));
            let t = self.set64();
            self.push(t);
            self.e(W::I64Const(0xffff_ffff));
            self.e(W::I64And);
            let lo = self.set64();
            crate::sem::put_reg(self, 0, 8, false, lo);
            self.push(t);
            self.e(W::I64Const(32));
            self.e(W::I64ShrU);
            let hi = self.set64();
            crate::sem::put_reg(self, 2, 8, false, hi);
            if i.mnemonic() == iced_x86::Mnemonic::Rdtscp {
                self.e(W::I32Const(-2));
                self.e(W::I64Const(0));
                self.e(W::I64Const(0));
                self.e(W::Call(F_FOP));
                let aux = self.set64();
                crate::sem::put_reg(self, 1, 8, false, aux);
            }
            return Lowered::Plain;
        }
        // (2026-11-24) a read of a segment selector or of CR2 (see `reads_sel_or_cr2`)
        if reads_sel_or_cr2(i) {
            use iced_x86::Register;
            let src = i.op1_register();
            if src == Register::CR2 && self.tlb != TLB_OFF {
                return Lowered::Reference;
            }
            self.n64 = 0;
            self.n32 = 0;
            self.cur_ip = here;
            self.ctx_addr();
            if src == Register::CR2 {
                self.e(W::I64Load(ma(ctx::CR2, 3)));
            } else {
                let k = match src {
                    Register::ES => 0,
                    Register::CS => 1,
                    Register::SS => 2,
                    Register::DS => 3,
                    Register::FS => 4,
                    _ => 5,
                };
                self.e(W::I32Load16U(ma(ctx::SEL + 2 * k, 1)));
                self.e(W::I64ExtendI32U);
            }
            let v = self.set64();
            let (r, size, high) = crate::sem::gpr_info(i.op0_register());
            crate::sem::put_reg(self, r, size, high, v);
            return Lowered::Plain;
        }
        // (2026-11-24) swapgs in kernel code: the GS base and the base kept for it change places in the context
        // block. (In user code the instruction faults: the reference runs it.)
        if i.mnemonic() == iced_x86::Mnemonic::Swapgs {
            if self.tlb != TLB_OFF {
                return Lowered::Reference;
            }
            self.ctx_addr();
            self.ctx_load64(ctx::KGS_BASE);
            self.ctx_addr();
            self.ctx_load64(ctx::GS_BASE);
            self.e(W::I64Store(ma(ctx::KGS_BASE, 3)));
            self.e(W::I64Store(ma(ctx::GS_BASE, 3)));
            return Lowered::Plain;
        }
        // Cli and sti in kernel code change the interrupt flag in the context block and go on
        if matches!(
            i.mnemonic(),
            iced_x86::Mnemonic::Cli | iced_x86::Mnemonic::Sti
        ) {
            let sti = i.mnemonic() == iced_x86::Mnemonic::Sti;
            // (in user code the instruction may fault; after `sti` one instruction runs before an interrupt
            // can be taken: if that instruction is the reference's, so is this one)
            let reference_next = after.is_none_or(|j| {
                is_terminal(j)
                    || matches!(
                        j.mnemonic(),
                        iced_x86::Mnemonic::Cli | iced_x86::Mnemonic::Sti
                    )
            });
            if self.tlb != TLB_OFF || (sti && reference_next) {
                return Lowered::Reference;
            }
            if sti {
                // an interrupt may be waiting for this: the reference runs the instruction
                self.ctx_load32(ctx::DEFER);
                self.open_if(false);
                self.interp_exits += 1;
                self.ctx_addr();
                self.e(W::I32Const(1));
                self.e(W::I32Store(ma(ctx::STEP, 2)));
                self.exit(TV::A(here), EXITED, why::REFERENCE);
                self.close();
            }
            self.ctx_addr();
            self.ctx_load64(ctx::RFLAGS_OTHER);
            if sti {
                self.e(W::I64Const(rflags::IF as i64));
                self.e(W::I64Or);
            } else {
                self.e(W::I64Const(!rflags::IF as i64));
                self.e(W::I64And);
            }
            self.e(W::I64Store(ma(ctx::RFLAGS_OTHER, 3)));
            return Lowered::Plain;
        }
        let frames = self.frames.len();
        let mut attempts = 0;
        let flow = loop {
            let mark = self.code.len();
            let before = (self.valid, self.dirty, self.known);
            self.n64 = 0;
            self.n32 = 0;
            self.nx = 0;
            self.unsupported = false;
            self.has_store = false;
            self.locked = None;
            self.is_locked = crate::step::is_locked(i);
            self.last_w = None;
            self.miss_tag = None;
            self.cur_ip = here;
            self.sp_prov.clear();
            self.sp_cur = self.sp_plan.as_ref().and_then(|p| p.get(&here).copied());
            self.start_dirty = self.dirty;
            self.redo_use = 0;
            self.redo_def = 0;
            let flow = sem::exec(self, i);
            if let Some((frame, _)) = self.locked.take() {
                // the end of the retry loop (if nothing went wrong while the instruction was translated)
                if self.frames.len() == frame + 1 {
                    self.close();
                } else {
                    self.unsupported = true;
                }
            }
            self.is_locked = false;
            let redo = self.redo_use | self.redo_def;
            attempts += 1;
            let failed = self.unsupported
                || matches!(
                    flow,
                    Flow::Unsupported | Flow::Exception(..) | Flow::Syscall | Flow::Halt
                )
                || (redo != 0 && attempts > 3);
            if failed || redo != 0 {
                // take the instruction's code back
                self.code.truncate(mark);
                while self.local_at.last().is_some_and(|p| *p as usize >= mark) {
                    self.local_at.pop();
                }
                self.frames.truncate(frames);
                self.hints.retain(|h| (h.0 as usize) < mark);
                self.conditional = 0;
                (self.valid, self.dirty, self.known) = before;
                if failed {
                    return Lowered::Reference;
                }
                // again, with the registers of its conditional parts loaded, and those it writes there counted
                // as written from its start
                let (use_, def) = (self.redo_use, self.redo_def);
                self.load_bits((use_ | def) & !self.valid);
                self.dirty |= def;
                continue;
            }
            break flow;
        };
        Lowered::Flow(match flow {
            Flow::Next => CFlow::Next,
            Flow::Jump(t) => CFlow::Branch(t),
            Flow::Branch(c, t) => CFlow::CondBranch(c, t),
            Flow::Call(t) => CFlow::Call(t),
            Flow::CallInd(v) => CFlow::CallInd(v),
            Flow::JumpInd(v) => CFlow::Jump(v),
            Flow::Ret(v) => CFlow::Ret(v),
            Flow::Unsupported | Flow::Exception(..) | Flow::Syscall | Flow::Halt => unreachable!(),
        })
    }

    fn valid(&self) -> u64 {
        self.valid as u64
    }
    fn set_valid(&mut self, v: u64) {
        self.valid = v as u32;
    }
    fn dirty(&self) -> u64 {
        self.dirty as u64
    }
    fn set_dirty(&mut self, d: u64) {
        self.dirty = d as u32;
    }
    fn known(&self) -> Self::Known {
        self.known
    }
    fn set_known(&mut self, k: Self::Known) {
        self.known = k;
    }
    /// (nothing inside one of an instruction's conditional parts)
    fn known_on_edge(&self) -> Self::Known {
        if self.conditional == 0 { self.known } else { None }
    }
    fn load(&mut self, bits: u64) {
        self.load_bits(bits as u32);
    }
    fn store_bits(&mut self, bits: u64) {
        Emitter::store_bits(self, bits as u32);
    }
    fn sync(&mut self) {
        Emitter::sync(self);
    }
    fn slot_for(&mut self, t: u64) -> Option<(u32, u64)> {
        (self.slot_for)(t)
    }

    /// In user code the guest's general registers are in locals only within a block, but the KEEP the unit uses
    /// most: the machine registers are then free for the stack check's two values, which live through the whole
    /// activation.
    fn keep(&self, user: bool) -> Option<usize> {
        user.then_some(if self.cbase == 0 { KEEP_MULTI } else { KEEP })
    }
    /// The stack plan of a user unit (the activation's one stack check), if it can have one.
    fn plan(&mut self, unit: &Unit, user: bool) {
        if !user {
            return;
        }
        if let Some((offs, lo, hi, below, above, off)) = stack_plan(unit, &is_terminal) {
            self.sp_off = off;
            self.sp_plan = Some(offs);
            self.sp_lo = lo;
            self.sp_hi = hi;
            self.sp_window = Some((below, above));
        }
    }
    /// The one stack check of this activation. rsp (in the context: nothing is in the locals yet) minus `below` and
    /// plus `above` bound every address the unit forms from rsp and a constant; if both ends are in one page and that
    /// page is remembered as writable, its place is kept for the whole activation.
    fn prologue(&mut self) {
        let Some((below, above)) = self.sp_window else {
            return;
        };
        let a = T64;
        let e = T32;
        self.ctx_load64(ctx::GPR + 32);
        self.e(W::I64Const(below));
        self.e(W::I64Sub);
        self.e(W::LocalTee(a));
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::LocalGet(a));
        self.e(W::I64Const(below + above - 1));
        self.e(W::I64Add);
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::I64Eq);
        self.e(W::LocalGet(a));
        self.e(W::I64Const(!0xfff));
        self.e(W::I64And);
        self.e(W::LocalGet(a));
        self.e(W::I32WrapI64);
        self.e(W::I32Const(12 - TLB_ENTRY_SHIFT as i32));
        self.e(W::I32ShrU);
        self.e(W::I32Const(((TLB_SIZE as i32) - 1) << TLB_ENTRY_SHIFT));
        self.e(W::I32And);
        let c = self.ctx_plus();
        let tlb = self.tlb;
        self.e(W::LocalTee(e));
        self.e(W::I64Load(ma(c + tlb + 8, 3)));
        self.e(W::I64Eq);
        self.e(W::I32And);
        self.e(W::If(BlockType::Empty));
        self.e(W::LocalGet(e));
        self.e(W::I64Load(ma(c + tlb + 16, 3)));
        self.e(W::LocalSet(L_SDELTA));
        self.e(W::I32Const(1));
        self.e(W::LocalSet(L_SOK));
        self.e(W::Else);
        self.e(W::End);
    }
    /// This way arrives at another depth of the stack than the target was planned at
    fn edge(&mut self, from: usize, to: u64) {
        if self.sp_off.contains(&(from, to)) {
            self.e(W::I32Const(0));
            self.e(W::LocalSet(L_SOK));
        }
    }
    /// The stack pointer as it is when the callee begins (the return address is pushed)
    fn call_begins(&mut self) -> Option<u32> {
        if self.sp_plan.is_none() {
            return None;
        }
        let t = self.t64();
        self.ctx_load64(ctx::GPR + 32);
        self.e(W::LocalSet(t));
        Some(t)
    }
    /// The callee came back to the right address; if it did not leave the stack pointer where a return leaves it,
    /// what the plan says about the stack no longer holds for this activation: from here on every stack reference
    /// is looked up as any other
    fn call_returned(&mut self, kept: Option<u32>) {
        let Some(t) = kept else { return };
        self.ctx_load64(ctx::GPR + 32);
        self.e(W::LocalGet(t));
        self.e(W::I64Const(8));
        self.e(W::I64Add);
        self.e(W::I64Ne);
        self.e(W::If(BlockType::Empty));
        self.e(W::I32Const(0));
        self.e(W::LocalSet(L_SOK));
        self.e(W::End);
    }
    fn entry_from_table(&mut self, l: u32) {
        if self.sp_plan.is_some() {
            self.off_plan(l);
        }
    }
    /// `jmp [table + index * 8]`
    fn table_jump(&mut self, _at: u64, i: &Instruction, gotos: &[u64]) -> Option<(usize, TV)> {
        use iced_x86::{Mnemonic, OpKind, Register};
        if i.mnemonic() != Mnemonic::Jmp
            || i.op0_kind() != OpKind::Memory
            || i.memory_base() != Register::None
            || i.memory_index() == Register::None
            || i.memory_index_scale() != 8
            || is_terminal(i)
        {
            return None;
        }
        let no = gotos.iter().position(|t| *t == i.memory_displacement64())?;
        let (r, _, _) = crate::sem::gpr_info(i.memory_index());
        let idx = crate::sem::get_reg(self, r, 8, false);
        Some((no, idx))
    }
}

/// How many general registers stay in locals from block to block in user code (`Lowering::keep`).
const KEEP: usize = 6;
/// The same for units of the form for several vCPUs (the block's place is a variable, which takes a register of its
/// own). (2026-11-24: 4 was tried; alternated with 6, the differences in all four workloads were within their spread.)
const KEEP_MULTI: usize = 6;

/// For a unit whose every change of rsp is by a constant: per instruction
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
    // A way that reaches a block at another depth than the block was planned at does not refuse the unit:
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
            for (_, i) in &blk.insns {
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
            let (_, last) = blk.insns.last().ok_or((0, String::new()))?;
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
            for t in successors(&X64, unit, b) {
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

/// For a unit that has a stack plan: per entry, whether it was planned at another depth of the stack
/// than the one the unit's indirect jumps leave with (every entry, if no such depth is known).
pub fn entries_off_plan(
    unit: &Unit,
    is_terminal: &dyn Fn(&Instruction) -> bool,
) -> Option<Vec<bool>> {
    let (offs, ..) = stack_plan_why(unit, is_terminal).ok()?;
    let mut out_at: Option<i64> = None;
    for b in &unit.blocks {
        let Some((_, l)) = b.insns.last() else { continue };
        if !matches!(l.flow_control(), FlowControl::IndirectBranch)
            || b.insns
                .iter()
                .any(|(_, i)| is_terminal(i) || i.mnemonic() == iced_x86::Mnemonic::Ret)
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

/// The stack plan of a user unit (the activation's one stack check), if it can have one.
fn stack_plan(unit: &Unit, is_terminal: &dyn Fn(&Instruction) -> bool) -> Option<StackPlan> {
    stack_plan_why(unit, is_terminal).ok()
}

/// A unit's function: x86-64's emitter on the shared assembly of the function ([`tm_engine::flow::assemble`]).
#[allow(clippy::too_many_arguments)]
pub fn emit(
    unit: &mut Unit,
    user: bool,
    slot: u32,
    tbase: u32,
    table: Option<EntryTable>,
    gotos: &[u64],
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(Op) -> u32,
    cbase: u64,
    guest64: bool,
) -> Emitted {
    let mut base = Base::new(
        Places {
            t64: T64,
            n64: N64,
            t32: T32,
            n32: N32,
            tx: TX,
            nx: NX,
            ctx: L_CTX,
            delta: L_DELTA,
        },
        guest64,
    );
    base.cbase = cbase;
    let em = Emitter {
        base,
        tbase,
        tlb: TLB_OFF + user as u64 * TLB_BYTES,
        known: None,
        valid: 0,
        dirty: 0,
        start_dirty: 0,
        redo_use: 0,
        redo_def: 0,
        conditional: 0,
        locked: None,
        is_locked: false,
        last_w: None,
        miss_tag: None,
        sp_plan: None,
        sp_off: Default::default(),
        sp_lo: 0,
        sp_hi: 0,
        sp_cur: None,
        sp_prov: Vec::new(),
        sp_window: None,
        slot_for,
        op_index,
    };
    tm_engine::flow::assemble(
        em,
        unit,
        Placement {
            slot,
            tbase,
            table,
            user,
            gotos,
        },
    )
}

/// The module of some units: their functions `f0`, `f1`, ...: each `() -> i32` (the status), importing the
/// memory, the table of units, the runtime functions and the glue's types.
pub fn module(fns: &[&Emitted], m: Memories) -> Vec<u8> {
    tm_engine::wasm::units_module(fns, &RT_IMPORTS, &glue_type, m)
}

/// In a unit's module, the types of the glue functions it calls come after its own and the imports'.
const FIRST_GLUE_TYPE: u32 = 1 + RT_IMPORTS.len() as u32;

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

/// The modules of the glue, each with the slot its function `f` goes into (in every vCPU's table).
///
/// - At `GLUE_BASE`: `f: () -> i32` calls the function at the table index in the context's `ENTER` word and
///   returns what it returns; if something is thrown out of it, it returns `EXITED` (the context block is then
///   as the thrower left it).
/// - After it, by kind: what translated code calls when the inline check of a load or a store misses. It calls
///   the runtime's `load` / `store`; if that raised an exception, it writes the values it was passed to the
///   context block (what the unit had not written yet), with the address of the instruction and the reason, and
///   throws. The frames of the units between it and the catching function are dropped: every unit below the one
///   that faulted wrote its state before it called.
pub fn glue_modules(m: Memories) -> Vec<(u32, Vec<u8>)> {
    let shared_memory = m.shared;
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
        // the runtime functions' (types 1..)
        for (_, p, r) in RT_IMPORTS {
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
        // the guest's memory (memory 1)
        imports.import("env", "guest", EntityType::Memory(m.guest()));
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
