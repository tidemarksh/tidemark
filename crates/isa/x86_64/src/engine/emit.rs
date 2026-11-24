//! A unit as a wasm function.
//!
//! The guest's general registers and the record of the last flag-setting operation live in wasm locals for the
//! whole activation of the unit. They are written to the context block only where someone else must see them: at
//! a call to another unit (the callee reads and writes the context) and when the unit leaves. Control flow inside
//! the unit is structured wasm control flow; there is no dispatch loop.

use iced_x86::Instruction;
use wasm_encoder::{BlockType, Encode, Instruction as W, MemArg, ValType};

use crate::arch::rflags;
use crate::engine::rt::{Op, TLB_BYTES, TLB_OFF, ctx, why};
use crate::engine::unit::{Unit, X86};
use crate::flags::FlagKind;
use crate::ops::{Bin, Cmp, Cond, FOp, Flow, Helper, Ops, RepCond, Un, VImm, VOp};
use crate::sem;
use tm_engine::flow::{Effect, Frame, Locals, Lowering, Placement, TB, TV};
use tm_engine::host::{EXITED, RT_IMPORTS};
pub use tm_engine::shape::EntryTable;

pub use tm_engine::wasm::MAX_DEPTH;
use tm_engine::wasm::Sink;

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
// (Almost every instruction needs at most 16 i64 temporaries and 4 i32; an instruction that needs more is left to
// the reference. Each local costs the compiler's first tier at every join of control flow, used or not.)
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
const F_MULHI: u32 = 6;
const F_SLOT: u32 = 7;
const F_VOP: u32 = 8;
const F_FOP: u32 = 9;
const F_CAS: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TX_(u32);

pub struct Emitter<'a> {
    code: Vec<u8>,
    /// branch hints: (offset in `code` of an `if`, 1 = likely taken, 0 = unlikely)
    hints: Vec<(u32, u8)>,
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
    cur_ip: u64,
    has_store: bool,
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

impl Sink for Emitter<'_> {
    fn e(&mut self, i: W) {
        i.encode(&mut self.code);
    }
    fn at(&self) -> u32 {
        self.code.len() as u32
    }
    fn hint(&mut self, likely: u32) {
        self.hints.push((self.code.len() as u32, likely as u8));
    }
}

impl<'a> Emitter<'a> {
    fn e(&mut self, i: W) {
        i.encode(&mut self.code);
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
        self.e(W::LocalGet(L_CTX));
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
        // (Each exit writes what is dirty where it is. One shared epilogue for the rare exits, writing the locals
        // named by a mask, makes the code smaller but slower: every register's local is then live at every such exit.)
        if let Some(k) = self
            .frames
            .iter()
            .rposition(|f| *f == Frame::Shared(self.dirty as u64))
        {
            self.push(rip);
            self.e(W::LocalSet(L_RIP));
            self.e(W::I32Const(status as i32));
            self.e(W::LocalSet(L_STATUS));
            self.e(W::I32Const(reason as i32));
            self.e(W::LocalSet(L_WHY));
            self.e(W::Br(self.depth_of(k)));
            return;
        }
        self.store_bits(self.dirty);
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
    /// After a runtime function that can raise an exception or notice a write to code.
    fn after_rt(&mut self) {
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
    fn attention_check(&mut self, at: u64) {
        self.ctx_load32(ctx::ATTN);
        self.open_if(false);
        self.exit(TV::A(at), EXITED, why::ATTENTION);
        self.close();
    }
    /// The arithmetic flags of the recorded operation, as an i64 on the stack.
    fn flags_value(&mut self) {
        self.need(FLAGS);
        for l in [L_FK, L_FSZ, L_FA, L_FB, L_FR, L_FX] {
            self.e(W::LocalGet(l));
        }
        self.e(W::Call(F_FLAGS));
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
        let table = self.tlb;
        // the page of the last byte: the entry's page only if the whole access is inside that page
        self.push(addr);
        tm_engine::wasm::tlb_last_page(self, size);
        self.push(addr);
        tm_engine::wasm::tlb_slot(self, L_CTX, e, table, write);
        e
    }
    /// The offset in linear memory of `addr`, for the entry in local `e`.
    fn tlb_address(&mut self, addr: TV, e: u32) {
        let table = self.tlb;
        self.push(addr);
        tm_engine::wasm::tlb_address(self, e, table);
    }
    fn load_inline(&mut self, addr: TV, size: u32, for_write: bool) -> TV {
        let v = self.t64();
        let e = self.tlb_hit(addr, size, for_write);
        self.open_if(true);
        self.tlb_address(addr, e);
        self.e(match size {
            1 => W::I64Load8U(ma(0, 0)),
            2 => W::I64Load16U(ma(0, 0)),
            4 => W::I64Load32U(ma(0, 0)),
            _ => W::I64Load(ma(0, 0)),
        });
        self.e(W::LocalSet(v));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(
            (size | if for_write { 0x100 } else { 0 }) as i32,
        ));
        self.e(W::Call(F_LOAD));
        self.e(W::LocalSet(v));
        self.after_rt();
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
            1 => W::I64AtomicRmw8CmpxchgU(ma(0, 0)),
            2 => W::I64AtomicRmw16CmpxchgU(ma(0, 1)),
            4 => W::I64AtomicRmw32CmpxchgU(ma(0, 2)),
            _ => W::I64AtomicRmwCmpxchg(ma(0, 3)),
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
        self.set64()
    }
    fn set_gpr(&mut self, r: usize, v: TV) {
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
                self.e(W::I32Const((op == Bin::MulHiS) as i32));
                self.e(W::Call(F_MULHI));
            }
        }
        self.set64()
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
        self.has_store = true;
        let e = self.tlb_hit(addr, size, true);
        self.open_if(true);
        self.tlb_address(addr, e);
        self.push(v);
        self.e(match size {
            1 => W::I64Store8(ma(0, 0)),
            2 => W::I64Store16(ma(0, 0)),
            4 => W::I64Store32(ma(0, 0)),
            _ => W::I64Store(ma(0, 0)),
        });
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(size as i32));
        self.push(v);
        self.e(W::Call(F_STORE));
        self.after_rt();
        self.close();
    }
    fn load128(&mut self, addr: TV) -> TX_ {
        let t = self.tx();
        let e = self.tlb_hit(addr, 16, false);
        self.open_if(true);
        self.tlb_address(addr, e);
        self.e(W::V128Load(ma(0, 0)));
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
        self.e(W::V128Store(ma(0, 0)));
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
        self.flags_value();
        self.e(W::I64Const(1));
        self.e(W::I64And);
        self.set64()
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
        self.vector(Op::I(op, imm), a, None)
    }
    fn vmask8(&mut self, a: TX_) -> TV {
        self.e(W::LocalGet(a.0));
        self.e(W::I8x16Bitmask);
        self.e(W::I64ExtendI32U);
        self.set64()
    }
    fn vshuf(&mut self, a: TX_, b: TX_, imm: u8, esize: u32) -> TX_ {
        self.vector(Op::S(imm, esize), a, Some(b))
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

impl Lowering for Emitter<'_> {
    type Insns = X86;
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

    fn insns(&self) -> &X86 {
        &X86
    }
    fn terminal(&self, _at: u64, i: &Instruction) -> bool {
        crate::sys::insn::is_sys_cached(i)
    }
    fn effect(&self, _at: u64, i: &Instruction) -> Effect {
        let (flow, info) = crate::probe::probe(i);
        let f = |on: bool| if on { FLAGS } else { 0 };
        let def =
            (info.gpr_def | info.gpr_cdef) as u32 | f(info.flags_kill || info.flags_cond_write);
        let used =
            info.gpr_use as u32 | f(info.flags_use || info.flags_merge || info.flags_cond_write);
        Effect {
            touched: (used | def) as u64,
            defs: def as u64,
            resets: matches!(
                flow,
                crate::probe::FlowKind::Call(_) | crate::probe::FlowKind::CallInd
            ),
        }
    }
    fn lower(&mut self, here: u64, i: Instruction) -> Option<tm_engine::flow::Flow> {
        use tm_engine::flow::Flow as F;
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
            self.is_locked = crate::step::is_locked(&i);
            self.cur_ip = here;
            self.start_dirty = self.dirty;
            self.redo_use = 0;
            self.redo_def = 0;
            let flow = sem::exec(self, &i);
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
                self.frames.truncate(frames);
                self.hints.retain(|h| (h.0 as usize) < mark);
                self.conditional = 0;
                (self.valid, self.dirty, self.known) = before;
                if failed {
                    return None;
                }
                // again, with the registers of its conditional parts loaded, and those it writes there counted as
                // written from its start
                let (use_, def) = (self.redo_use, self.redo_def);
                self.load_bits((use_ | def) & !self.valid);
                self.dirty |= def;
                continue;
            }
            break flow;
        };
        Some(match flow {
            Flow::Next => F::Next,
            Flow::Jump(t) => F::Branch(t),
            Flow::Branch(c, t) => F::CondBranch(c, t),
            Flow::Call(t) => F::Call(t),
            Flow::CallInd(v) => F::CallInd(v),
            Flow::JumpInd(v) => F::Jump(v),
            Flow::Ret(v) => F::Ret(v),
            Flow::Unsupported | Flow::Exception(..) | Flow::Syscall | Flow::Halt => unreachable!(),
        })
    }
    fn has_store(&self) -> bool {
        self.has_store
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
    fn forget_known(&mut self) {
        self.known = None;
    }
    fn load(&mut self, bits: u64) {
        self.load_bits(bits as u32 & !self.valid);
    }
    fn store_bits(&mut self, bits: u64) {
        Emitter::store_bits(self, bits as u32);
    }
    fn sync(&mut self) {
        Emitter::sync(self);
    }
    fn attention_check(&mut self, at: u64) {
        Emitter::attention_check(self, at);
    }
    fn frames(&self) -> &[Frame] {
        &self.frames
    }
    fn depth_of(&self, k: usize) -> u32 {
        Emitter::depth_of(self, k)
    }
    fn open(&mut self, what: W<'static>, f: Frame) {
        Emitter::open(self, what, f);
    }
    fn open_if(&mut self, likely: bool) {
        Emitter::open_if(self, likely);
    }
    fn close(&mut self) {
        Emitter::close(self);
    }
    fn push(&mut self, v: TV) {
        Emitter::push(self, v);
    }
    fn push_b(&mut self, b: TB) {
        Emitter::push_b(self, b);
    }
    fn t32(&mut self) -> u32 {
        Emitter::t32(self)
    }
    fn t64(&mut self) -> u32 {
        Emitter::t64(self)
    }
    fn set64(&mut self) -> TV {
        Emitter::set64(self)
    }
    fn ctx_addr(&mut self) {
        Emitter::ctx_addr(self);
    }
    fn ctx_load64(&mut self, off: u64) {
        Emitter::ctx_load64(self, off);
    }
    fn ctx_load32(&mut self, off: u64) {
        Emitter::ctx_load32(self, off);
    }
    fn exit(&mut self, pc: TV, status: u32, why: u32) {
        Emitter::exit(self, pc, status, why);
    }
    fn slot_for(&mut self, t: u64) -> Option<(u32, u64)> {
        (self.slot_for)(t)
    }
}

/// The entries that structured control flow makes necessary are added to the unit: after this its entries are
/// final.
pub fn settle_entries(unit: &mut Unit) {
    tm_engine::flow::settle_entries(&X86, unit);
}

pub struct Emitted {
    pub wasm: Vec<u8>,
}

/// The module of a unit: one function `f: () -> i32` (the status), importing the memory, the table of units and the
/// runtime functions. `user`: the unit runs at CPL 3. `table`: its table of entries by address, if it has indirect
/// jumps. Entries may be added to the unit (targets of edges that go through the head).
#[allow(clippy::too_many_arguments)]
pub fn emit(
    unit: &mut Unit,
    user: bool,
    slot: u32,
    tbase: u32,
    table: Option<EntryTable>,
    shared_memory: bool,
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(Op) -> u32,
) -> Emitted {
    let em = Emitter {
        code: Vec::new(),
        hints: Vec::new(),
        tlb: TLB_OFF + user as u64 * TLB_BYTES,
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
        cur_ip: 0,
        has_store: false,
        slot_for,
        op_index,
    };
    let placement = Placement {
        slot,
        tbase,
        table,
        user,
    };
    let mut em = tm_engine::flow::assemble(em, unit, placement);
    use ValType::{I32, I64};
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
    let imports: Vec<(&str, &[ValType], &[ValType])> = RT_IMPORTS
        .iter()
        .zip(sigs)
        .map(|(n, (p, r))| (*n, p, r))
        .collect();
    let code = tm_engine::wasm::Code {
        code: std::mem::take(&mut em.code),
        hints: em.hints.iter().map(|&(at, v)| (at, v as u32)).collect(),
    };
    // the function is named after the guest address of the unit's entry (as translated): V8 passes the name on to
    // profilers, which is how a sample in translated code is traced back to the guest's function
    let wasm = tm_engine::wasm::unit_module(&tm_engine::wasm::UnitModule {
        imports: &imports,
        locals: &[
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
        ],
        code: &code,
        shared_memory,
        name: &format!("g{:x}", unit.entry),
    });
    Emitted { wasm }
}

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
