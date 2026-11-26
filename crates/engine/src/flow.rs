//! The control flow of a unit's wasm function, for every instruction set: the head that branches to the entry asked
//! for, the blocks of guest code nested as structured control flow needs, the transfers between them, calls and tail
//! calls to other units, the exits to the dispatcher, and which locals hold the guest's registers where. What one
//! guest instruction does is the instruction set's ([`Lowering::lower`]); everything around it is here.

use wasm_encoder::{BlockType, Instruction as W, ValType};

use crate::emit::Base;
use crate::host::{EXITED, RETURNED};
use crate::layout::{CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF, ctx, why};
use crate::shape::{EntryTable, Shape, shape};
use crate::unit::{Insns, Unit, successors};
use crate::wasm::{HeadLocals, Sink, ma};

/// A 64-bit value where code is being emitted: a constant, a local, or an address of the unit's code as it was
/// when translated (where the code is now is this plus the delta).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TV {
    C(u64),
    L(u32),
    A(u64),
}

/// A condition where code is being emitted: a constant or an i32 local.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TB {
    C(bool),
    L(u32),
}

/// What an open wasm block is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Frame {
    /// the block around the whole body: leaving the unit branches to its end
    Exit,
    /// a block whose end is an exit that writes exactly these locals to the context block: shared by the places
    /// inside it that leave the unit with this set of written locals
    Shared(u64),
    Loop(usize),
    /// a block whose end is where this block of the unit starts
    Followed(usize),
    /// control flow inside one instruction, or the arm of a conditional branch
    Inner,
}

/// Where control goes after one guest instruction, as its lowering found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    Next,
    /// a direct jump
    Branch(u64),
    /// a conditional direct jump: taken when the condition holds, else the next instruction
    CondBranch(TB, u64),
    /// a call to a direct target (the return address is where the instruction set keeps it)
    Call(u64),
    CallInd(TV),
    /// an indirect jump
    Jump(TV),
    Ret(TV),
}

/// What an instruction does to the locals that hold the guest's registers (bit per local group, as the instruction
/// set numbers them), for planning which are loaded and stored where.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Effect {
    /// read or written
    pub touched: u64,
    pub defs: u64,
    /// after it, nothing is known of the locals (a call, an instruction run by a runtime function on the context
    /// block)
    pub resets: bool,
}

/// The wasm locals the control flow uses (the instruction set places them).
#[derive(Clone, Copy, Debug)]
pub struct Locals {
    /// the start of the vCPU's block in linear memory
    pub ctx: u32,
    /// which entry of the unit to continue at
    pub entry: u32,
    /// where the unit's code is now, less where it was translated
    pub delta: u32,
    /// the guest's program counter, at the head
    pub pc: u32,
    /// the function's status
    pub status: u32,
    /// set when guest code was written: the unit leaves at the next transfer of control
    pub leave: u32,
    /// a unit's table index, or an entry index (i32 scratch)
    pub e: u32,
    /// why the unit is left, before a branch to a shared exit
    pub why: u32,
}

/// An instruction set's emitter: its lowering of one guest instruction, where it keeps the guest's registers, and
/// the shared primitives ([`Base`], which it dereferences to).
pub trait Lowering: Sink + std::ops::DerefMut<Target = Base> {
    type Insns: Insns;
    /// what is known of the flags where code is being emitted (dropped where paths join)
    type Known: Copy;
    /// the locals the control flow uses
    const LOCALS: Locals;
    /// the context block's word that holds the guest's program counter
    const PC: u64;
    /// the import index of the runtime's `slot` (the unit for a guest address)
    const F_SLOT: u32;
    /// every register group (what a block is entered with when nothing is known)
    const ALL: u64;

    fn insns(&self) -> &Self::Insns;
    /// The instruction is left to the reference: the unit leaves before it.
    fn terminal(&self, at: u64, i: &<Self::Insns as Insns>::Insn) -> bool;
    fn effect(&self, at: u64, i: &<Self::Insns as Insns>::Insn) -> Effect;
    /// The code of the instruction at `at`, and where control goes after it; None: the instruction is left to the
    /// reference, and the lowering has taken back what it emitted for it. Sets `has_store` if it may store.
    fn lower(&mut self, at: u64, i: <Self::Insns as Insns>::Insn) -> Option<Flow>;

    fn valid(&self) -> u64;
    fn set_valid(&mut self, v: u64);
    fn dirty(&self) -> u64;
    fn set_dirty(&mut self, d: u64);
    fn known(&self) -> Self::Known;
    fn set_known(&mut self, k: Self::Known);
    fn forget_known(&mut self);
    /// Load the locals of `bits` that are not valid.
    fn load(&mut self, bits: u64);
    /// Store the locals of `bits` to the context block.
    fn store_bits(&mut self, bits: u64);
    /// Store every dirty local.
    fn sync(&mut self);
    /// Leave the unit: the guest continues at `pc`, with this status and reason.
    fn exit(&mut self, pc: TV, status: u32, why: u32);
    /// The slot of the unit of a direct callee or branch target outside the function, and the address its code was
    /// translated at.
    fn slot_for(&mut self, t: u64) -> Option<(u32, u64)>;

    /// Leave for the dispatcher at `at` if attention is asked for.
    fn attention_check(&mut self, at: u64) {
        self.ctx_load32(ctx::ATTN);
        self.open_if(false);
        self.exit(TV::A(at), EXITED, why::ATTENTION);
        self.close();
    }
    /// After a runtime function: an exception leaves the unit with the state before this instruction; code that
    /// was written makes the unit leave at its next transfer of control.
    fn after_rt(&mut self) {
        let l = Self::LOCALS;
        self.ctx_load32(ctx::EXC);
        self.e(W::LocalTee(l.e));
        self.open_if(false);
        self.e(W::LocalGet(l.e));
        self.e(W::I32Const(1));
        self.e(W::I32Eq);
        self.open(W::If(BlockType::Empty), Frame::Inner);
        // an exception: the dispatcher delivers it with the state before this instruction
        let at = self.cur_ip;
        self.exit(TV::A(at), EXITED, why::EXCEPTION);
        self.close();
        // code was written: finish this instruction, then leave
        self.e(W::I32Const(1));
        self.e(W::LocalSet(l.leave));
        self.ctx_addr();
        self.e(W::I32Const(0));
        self.e(W::I32Store(ma(ctx::EXC, 2)));
        self.close();
    }
}

struct Body<'u, E: Lowering> {
    em: E,
    unit: &'u Unit<<E::Insns as Insns>::Insn>,
    succ: &'u [Vec<usize>],
    shape: &'u Shape,
    /// the index of the head: not a block of guest code, but the place that branches to the entry asked for
    root: usize,
    /// this unit's slot
    slot: u32,
    /// table index of slot 0
    tbase: u32,
    /// the table that maps (address - lo) to an entry index, for indirect jumps
    table: Option<EntryTable>,
    /// offset, in the vCPU's block, of the table of indirect call targets for this unit's level
    calls: u64,
    /// for each block (and the head): which locals are valid and which are dirty when it is entered
    ins: &'u [(u64, u64)],
}

impl<E: Lowering> Body<'_, E> {
    fn frame(&self, f: Frame) -> u32 {
        let k = self.em.frames.iter().rposition(|x| *x == f).expect("frame");
        self.em.depth_of(k)
    }

    /// Emit block `x` and everything it dominates. Every path of the emitted code ends in a branch.
    fn tree(&mut self, mut x: usize) {
        let mut carry_known = false;
        loop {
            let header = self.shape.loop_header[x];
            let mut merges: Vec<usize> = self.shape.children[x]
                .iter()
                .copied()
                .filter(|&y| self.shape.merge[y])
                .collect();
            merges.sort_by_key(|&y| std::cmp::Reverse(self.shape.rpo[y]));
            self.em.set_valid(self.ins[x].0);
            self.em.set_dirty(self.ins[x].1);
            // what is known of the flags holds only if the block before is the only way here
            if !std::mem::take(&mut carry_known) {
                self.em.forget_known();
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
                    Some(t) => {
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
                        self.enter_at(k);
                    }
                    // a jump out of the function: a tail call
                    None => match self.em.slot_for(target) {
                        Some((slot, orig)) => self.tail_call(target, slot, orig),
                        None => self.call_exit(TV::A(target), 2),
                    },
                }
                return None;
            }
        };
        self.reconcile(t);
        if self.shape.rpo[t] <= self.shape.rpo[x] {
            let d = self.frame(Frame::Loop(t));
            self.em.e(W::Br(d));
            None
        } else if self.shape.merge[t] {
            let d = self.frame(Frame::Followed(t));
            self.em.e(W::Br(d));
            None
        } else {
            Some(t)
        }
    }

    /// Bring the locals to the state block `t` is entered in (code for the edge to it).
    fn reconcile(&mut self, t: usize) {
        let (valid, dirty) = self.ins[t];
        self.em.load(valid);
        self.em.store_bits(self.em.dirty() & !dirty);
    }

    /// Continue at entry `k` of this unit: back to the head.
    fn enter_at(&mut self, k: u32) {
        self.reconcile(self.root);
        self.em.e(W::I32Const(k as i32));
        self.em.e(W::LocalSet(E::LOCALS.entry));
        let d = self.frame(Frame::Loop(self.root));
        self.em.e(W::Br(d));
    }

    /// The head: branch to the entry asked for.
    fn head(&mut self) {
        // (an index that is not an entry leaves as we came: the prologue has prepared that)
        let targets: Vec<u32> = self
            .unit
            .entries
            .iter()
            .map(|e| self.frame(Frame::Followed(self.unit.index[e])))
            .collect();
        let default = self.frame(Frame::Exit);
        self.em.e(W::LocalGet(E::LOCALS.entry));
        self.em.e(W::BrTable(targets.into(), default));
    }

    /// Call the unit in the table slot on the stack (an i32), for the guest call to `target` that returns to `next`.
    fn call_slot(&mut self, target: TV, next: u64) {
        let slot = self.em.t32();
        self.em.e(W::LocalSet(slot));
        self.em.sync();
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(E::PC, 3)));
        self.em.ctx_addr();
        self.em.e(W::I32Const(0));
        self.em.e(W::I32Store(ma(ctx::ENTRY, 2)));
        // (the table is 64-bit, as the module's: its index is an i64)
        self.em.e(W::LocalGet(slot));
        self.em.e(W::I64ExtendI32U);
        self.em.e(W::CallIndirect {
            type_index: 0,
            table_index: 0,
        });
        self.em.e(W::LocalSet(E::LOCALS.e));
        // the callee may have written anything
        self.em.set_valid(0);
        self.em.forget_known();
        // the callee left for the dispatcher, or returned somewhere else than after the call
        self.em.e(W::LocalGet(E::LOCALS.e));
        self.em.ctx_load64(E::PC);
        self.em.push(TV::A(next));
        self.em.e(W::I64Ne);
        self.em.e(W::I32Or);
        self.em.open_if(false);
        // (if the callee did not start, the dispatcher is at the target of a call)
        self.em.ctx_addr();
        self.em.ctx_load64(E::PC);
        self.em.push(target);
        self.em.e(W::I64Eq);
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.ctx_load64(E::PC);
        let r = self.em.set64();
        self.em.exit(r, EXITED, why::CALLEE_LEFT);
        self.em.close();
    }

    /// The guest jumps to another function: this activation ends and that function's begins (a wasm tail call).
    fn tail_call(&mut self, target: u64, slot: u32, orig: u64) {
        self.callee_delta(target, orig);
        self.em.e(W::I32Const((self.tbase + slot) as i32));
        self.tail_call_slot(TV::A(target));
    }

    /// Tell the unit about to be called where its code is now.
    fn callee_delta(&mut self, target: u64, orig: u64) {
        self.em.ctx_addr();
        self.em.e(W::LocalGet(E::LOCALS.delta));
        self.em.e(W::I64Const(target.wrapping_sub(orig) as i64));
        self.em.e(W::I64Add);
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
    }

    /// The tail call to the unit whose table index is on the stack.
    fn tail_call_slot(&mut self, target: TV) {
        let index = self.em.t32();
        self.em.e(W::LocalSet(index));
        self.em.store_bits(self.em.dirty());
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(E::PC, 3)));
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
        self.em.e(W::I64ExtendI32U);
        self.em.e(W::ReturnCallIndirect {
            type_index: 0,
            table_index: 0,
        });
    }

    /// Leaves in the scratch local `e` the table index of the unit for the function at `v`, or a negative number if
    /// there is none now: from the table of call targets, or from the runtime (which fills the table).
    fn unit_index(&mut self, v: TV) {
        let l = E::LOCALS;
        // (the entry's address: an i64, as every address)
        let k = self.em.t64();
        self.em.push(v);
        self.em.e(W::I64Const(2));
        self.em.e(W::I64ShrU);
        self.em.e(W::I64Const(CALLS as i64 - 1));
        self.em.e(W::I64And);
        self.em.e(W::I64Const(5));
        self.em.e(W::I64Shl);
        self.em.e(W::LocalGet(l.ctx));
        self.em.e(W::I64Add);
        self.em.e(W::LocalTee(k));
        self.em.e(W::I64Load(ma(self.calls, 3)));
        self.em.push(v);
        self.em.e(W::I64Eq);
        self.em.open_if(true);
        self.em.e(W::LocalGet(k));
        self.em.e(W::I32Load(ma(self.calls + 8, 2)));
        self.em.e(W::I32Const(1));
        self.em.e(W::I32Sub);
        self.em.e(W::LocalSet(l.e));
        self.em.ctx_addr();
        self.em.e(W::LocalGet(k));
        self.em.e(W::I64Load(ma(self.calls + 16, 3)));
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
        self.em.e(W::Else);
        self.em.push(v);
        self.em.e(W::Call(E::F_SLOT));
        self.em.e(W::LocalTee(l.e));
        self.em.e(W::I32Const(0));
        self.em.e(W::I32GeS);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        self.em.e(W::LocalGet(l.e));
        self.em.e(W::I32Const(self.tbase as i32));
        self.em.e(W::I32Add);
        self.em.e(W::LocalSet(l.e));
        self.em.close();
        self.em.close();
    }

    /// Leave for the dispatcher at the target of a call (1) or of a jump out of the function (2).
    fn call_exit(&mut self, target: TV, kind: i32) {
        self.em.ctx_addr();
        self.em.e(W::I32Const(kind));
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.exit(target, EXITED, why::NO_UNIT);
    }

    /// `goto` where the result cannot be handed back: emit the block here.
    fn goto_now(&mut self, x: usize, target: u64) {
        if let Some(t) = self.goto(x, target) {
            self.tree(t);
        }
    }

    /// The instruction at `at` is run by the reference.
    fn interp_exit(&mut self, at: u64) {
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
        // The exits of the block, chained by the set of written locals: each exit branches to the end of the
        // innermost block whose set covers what it has written, and the code at each block's end stores what that
        // set adds to the next inner one (one store per written register).
        let mut masks: Vec<u64> = Vec::new();
        let mut d = self.ins[x].1;
        for (here, i) in &self.unit.blocks[x].insns {
            if masks.last().is_none_or(|l| *l != d) {
                masks.push(d);
            }
            if self.em.terminal(*here, i) {
                break;
            }
            let fx = self.em.effect(*here, i);
            if fx.resets {
                break;
            }
            d |= fx.defs;
        }
        if masks.last().is_none_or(|l| *l != d) {
            masks.push(d);
        }
        self.em.open(W::Block(BlockType::Empty), Frame::Inner);
        for &m in &masks {
            self.em.open(W::Block(BlockType::Empty), Frame::Shared(m));
        }
        let r = self.block_body(x, tail);
        if r.is_some() {
            // the code goes on after the exits
            self.em.e(W::Br(masks.len() as u32));
        }
        for k in (0..masks.len()).rev() {
            self.em.close();
            self.em
                .store_bits(masks[k] & !if k > 0 { masks[k - 1] } else { 0 });
        }
        self.em.ctx_addr();
        self.em.e(W::LocalGet(E::LOCALS.why));
        self.em.e(W::I32Store(ma(ctx::WHY, 2)));
        let k = self
            .em
            .frames
            .iter()
            .position(|f| *f == Frame::Exit)
            .expect("exit frame");
        self.em.e(W::Br(self.em.depth_of(k)));
        self.em.close();
        r
    }

    fn block_body(&mut self, x: usize, tail: bool) -> Option<usize> {
        if x == self.root {
            self.head();
            return None;
        }
        let blk = &self.unit.blocks[x];
        self.em.set_valid(self.ins[x].0);
        self.em.set_dirty(self.ins[x].1);
        let mut block_stored = false;
        let n_insns = blk.insns.len();
        for (n, &(here, i)) in blk.insns.iter().enumerate() {
            let last = n + 1 == n_insns;
            let next = self.em.insns().next(here, &i);
            if self.em.terminal(here, &i) {
                self.interp_exit(here);
                return None;
            }
            let Some(flow) = self.em.lower(here, i) else {
                // the reference runs it
                self.interp_exit(here);
                return None;
            };
            // Code that was written is looked at where control is transferred (the processor's rule: new code is
            // seen at the next branch): once, at the end of a block that stored.
            block_stored |= self.em.has_store;
            let leave_to = |b: &mut Self, pc: TV| {
                if block_stored && last {
                    b.em.e(W::LocalGet(E::LOCALS.leave));
                    b.em.open_if(false);
                    b.em.exit(pc, EXITED, why::CODE_WRITTEN);
                    b.em.close();
                }
            };
            match flow {
                Flow::Next => {
                    leave_to(self, TV::A(next));
                    if last {
                        return self.tail(x, next, tail);
                    }
                }
                Flow::Branch(t) => {
                    leave_to(self, TV::A(t));
                    return self.tail(x, t, tail);
                }
                Flow::CondBranch(c, t) => match c {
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
                            self.em.e(W::LocalGet(E::LOCALS.leave));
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
                        let fork = (self.em.valid(), self.em.dirty(), self.em.known());
                        self.goto_now(x, t);
                        self.em.set_valid(fork.0);
                        self.em.set_dirty(fork.1);
                        self.em.set_known(fork.2);
                        self.em.close();
                        return self.tail(x, next, tail);
                    }
                },
                Flow::Call(t) => {
                    leave_to(self, TV::A(t));
                    match self.em.slot_for(t) {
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
                    self.em.e(W::LocalGet(E::LOCALS.e));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32LtS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.call_exit(v, 1);
                    self.em.close();
                    self.em.e(W::LocalGet(E::LOCALS.e));
                    self.call_slot(v, next);
                    return self.tail(x, next, tail);
                }
                Flow::Jump(v) => {
                    leave_to(self, v);
                    // every way on needs the context block current
                    self.em.sync();
                    self.em.attention_check(here);
                    if let Some(table) = self.table {
                        self.jump_into(v, table);
                    }
                    // another function (a tail call through a pointer, a stub of the dynamic linker): its unit, if
                    // there is one now
                    self.unit_index(v);
                    self.em.e(W::LocalGet(E::LOCALS.e));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32GeS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.em.e(W::LocalGet(E::LOCALS.e));
                    self.tail_call_slot(v);
                    self.em.close();
                    // a place in this function that is not an entry yet (the dispatcher learns it), or code with
                    // no unit
                    self.em.ctx_addr();
                    self.em.e(W::I32Const(self.slot as i32 + 1));
                    self.em.e(W::I32Store(ma(ctx::JSLOT, 2)));
                    self.em.ctx_addr();
                    self.em.e(W::LocalGet(E::LOCALS.delta));
                    self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
                    self.em.exit(v, EXITED, why::INDIRECT_JUMP);
                    return None;
                }
                Flow::Ret(v) => {
                    leave_to(self, v);
                    self.em.exit(v, RETURNED, why::RETURNED);
                    return None;
                }
            }
        }
        unreachable!("a block has at least one instruction")
    }

    /// An indirect jump to an entry of this function goes through the head (the table of entries by address).
    fn jump_into(&mut self, v: TV, table: EntryTable) {
        let l = E::LOCALS;
        let size = self.unit.hi - self.unit.lo;
        let off = self.em.t64();
        // (the cell's address: an i64)
        let at = self.em.t64();
        self.em.push(v);
        self.em.e(W::LocalGet(l.delta));
        self.em.e(W::I64Sub);
        self.em.e(W::I64Const(self.unit.lo as i64));
        self.em.e(W::I64Sub);
        self.em.e(W::LocalTee(off));
        self.em.e(W::I64Const(size as i64));
        self.em.e(W::I64LtU);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        // the table's cells are (offset, entry index); an offset is in the first cell free at or after its own when
        // it was put in, so it is looked for from there to the first empty cell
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
        self.em.e(W::I64ExtendI32U);
        self.em.e(W::I64Const(3));
        self.em.e(W::I64Shl);
        self.em.ctx_addr();
        self.em.e(W::I64Load(ma(
            CELLS_OFF + self.slot as u64 * CELL_BYTES + 16,
            3,
        )));
        self.em.e(W::I64Add);
        self.em.e(W::LocalTee(at));
        self.em.e(W::I32Load(ma(0, 2)));
        self.em.e(W::LocalTee(l.e));
        self.em.e(W::LocalGet(off));
        self.em.e(W::I32WrapI64);
        self.em.e(W::I32Eq);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        self.em.e(W::LocalGet(at));
        self.em.e(W::I32Load(ma(4, 2)));
        self.em.e(W::LocalSet(l.entry));
        let d = self.frame(Frame::Loop(self.root));
        self.em.e(W::Br(d));
        self.em.close();
        // an empty cell: not an entry
        self.em.e(W::LocalGet(l.e));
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
fn entry_states<E: Lowering>(
    em: &E,
    unit: &Unit<<E::Insns as Insns>::Insn>,
    succ: &[Vec<usize>],
    shape: &Shape,
    root: usize,
) -> Vec<(u64, u64)> {
    let n = succ.len();
    // what each instruction of a block touches and writes, and whether nothing is known after it
    let effect: Vec<Vec<Effect>> = (0..root)
        .map(|b| {
            unit.blocks[b]
                .insns
                .iter()
                .take_while(|(a, i)| !em.terminal(*a, i))
                .map(|(a, i)| em.effect(*a, i))
                .collect()
        })
        .collect();
    let out = |b: usize, (mut v, mut d): (u64, u64)| -> (u64, u64) {
        if b == root {
            return (0, 0);
        }
        for fx in &effect[b] {
            v |= fx.touched;
            d |= fx.defs;
            if fx.resets {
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
    let mut ins = vec![(E::ALL, 0u64); n];
    ins[root] = (0, 0);
    // valid: what all predecessors agree on
    loop {
        let mut changed = false;
        for &b in &order {
            if b == root {
                continue;
            }
            let v = preds[b]
                .iter()
                .fold(E::ALL, |acc, &p| acc & out(p, ins[p]).0);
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

/// The entries that structured control flow makes necessary (the targets of the edges it cannot express) are added
/// to the unit: after this its entries are final.
pub fn settle_entries<S: Insns>(set: &S, unit: &mut Unit<S::Insn>) {
    let root = unit.blocks.len();
    loop {
        let mut succ: Vec<Vec<usize>> = (0..root).map(|b| successors(set, unit, b)).collect();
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

/// What a unit's function is assembled with besides its code.
pub struct Placement {
    /// this unit's slot, and the table index of slot 0
    pub slot: u32,
    pub tbase: u32,
    /// the unit's table of entries by address, if it has indirect jumps
    pub table: Option<EntryTable>,
    /// the code runs at the lower privilege level (its own tables of translations and call targets)
    pub user: bool,
}

/// The body of a unit's function: the head (which reads the context block and branches to the entry asked for),
/// the guest code's blocks, the exits, the tail. Entries may be added to the unit (targets of edges that go through
/// the head). Returns the emitter, with the code in it.
pub fn assemble<E: Lowering>(
    mut em: E,
    unit: &mut Unit<<E::Insns as Insns>::Insn>,
    p: Placement,
) -> E {
    // the flow graph, with the head as one more node that leads to every entry; an edge that structured control
    // flow cannot express is taken through the head, so its target becomes an entry
    let root = unit.blocks.len();
    let (succ, shp) = loop {
        let mut succ: Vec<Vec<usize>> =
            (0..root).map(|b| successors(em.insns(), unit, b)).collect();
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
    let unit: &Unit<_> = unit;
    let ins = entry_states(&em, unit, &succ, &shp, root);
    let l = E::LOCALS;
    let head_locals = HeadLocals {
        ctx: l.ctx,
        entry: l.entry,
        delta: l.delta,
        pc: l.pc,
        status: l.status,
    };
    crate::wasm::head(&mut em, head_locals, p.slot, E::PC);
    em.open(W::Block(BlockType::Empty), Frame::Exit);
    let mut b = Body {
        em,
        unit,
        succ: &succ,
        shape: &shp,
        root,
        slot: p.slot,
        tbase: p.tbase,
        table: p.table,
        calls: CALLS_OFF + p.user as u64 * CALLS_BYTES,
        ins: &ins,
    };
    b.tree(root);
    let mut em = b.em;
    em.e(W::Unreachable);
    em.close();
    crate::wasm::tail(&mut em, head_locals, E::PC);
    em
}
