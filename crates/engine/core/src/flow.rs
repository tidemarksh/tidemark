//! A unit's wasm function, for every instruction set: the prologue and epilogue, the head that branches to the entry
//! asked for, the blocks of guest code nested as structured control flow needs, the transfers between them, calls
//! and tail calls to other units, the exits to the dispatcher, which locals hold the guest's registers where, the
//! locals declared. What one guest instruction does is the instruction set's ([`Lowering::lower`]); everything
//! around it is here.

use std::collections::HashMap;

use wasm_encoder::{BlockType, Instruction as W, ValType};

use crate::emit::Base;
use crate::host::{EXITED, RETURNED};
use crate::layout::{
    CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELL_USED, CELLS_OFF, ctx, step, why,
};
use crate::shape::{EntryTable, Shape, shape};
use crate::unit::{Insns, Unit, successors};
use crate::wasm::{MAX_DEPTH, Sink, ma};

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

/// Where an instruction set that plans the stack (`crate::stack`) keeps what the plan needs.
#[derive(Clone, Copy, Debug)]
pub struct StackPlace {
    /// the context block's word of the stack pointer
    pub sp: u64,
    /// the bytes a call puts below the stack pointer (the return address), which the callee takes off as it returns
    pub call_push: i64,
    /// the locals: whether the window's page was found writable (i32), and its difference to the guest's memory (i64)
    pub sok: u32,
    pub sdelta: u32,
    /// whether a unit with a table of entries (indirect jumps into it) may be planned (the instruction set then marks
    /// the table's entries planned at another depth, `stack::entries_off_plan`)
    pub with_tables: bool,
}

/// What the lowering of one guest instruction came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lowered {
    /// its code, and where control goes after it
    Flow(Flow),
    /// its code; it goes on to the next instruction, and the unit does not look for written code after it (an
    /// instruction translated code does on the context block alone, such as a read of the time-stamp counter)
    Plain,
    /// the reference runs it: the lowering has taken back what it emitted for it
    Reference,
}

/// An instruction set's emitter: its lowering of one guest instruction, where it keeps the guest's registers, and
/// the shared primitives ([`Base`], which it dereferences to). What only some instruction sets have (a plan of the
/// stack, the guest's jump tables read when translating, registers kept from block to block) has a default that
/// does nothing.
pub trait Lowering: Sink + std::ops::DerefMut<Target = Base> {
    type Insns: Insns;
    /// what is known of the flags where code is being emitted (dropped where paths join); its default: nothing
    type Known: Copy + PartialEq + Default;
    /// the locals the control flow uses
    const LOCALS: Locals;
    /// the context block's word that holds the guest's program counter
    const PC: u64;
    /// the import index of the runtime's `slot` (the unit for a guest address)
    const F_SLOT: u32;
    /// every register group (what a block is entered with when nothing is known)
    const ALL: u64;
    /// the register groups that may be kept in locals from block to block when only some are (`keep`)
    const KEEPABLE: u64 = 0;
    /// The unit function's locals, by groups (count, type), in the numbering the code is written with. Only the
    /// locals the code names are declared (V8's first tier keeps a record of every local at every join of control
    /// flow, and clears the stack slots of all of them when the function is entered); fewer than 128.
    const LOCAL_KINDS: &'static [(u32, ValType)];

    fn insns(&self) -> &Self::Insns;
    /// The instruction is left to the reference: the unit leaves before it.
    fn terminal(&self, at: u64, i: &<Self::Insns as Insns>::Insn) -> bool;
    /// What the dispatcher is told of an instruction left to the reference (`layout::step`: it may run some itself).
    fn reference_kind(&self, _at: u64, _i: &<Self::Insns as Insns>::Insn) -> u32 {
        step::REFERENCE
    }
    fn effect(&self, at: u64, i: &<Self::Insns as Insns>::Insn) -> Effect;
    /// The code of the instruction at `at` (`after`: the instruction after it in the block, if any). Sets
    /// `has_store` if it may store.
    fn lower(
        &mut self,
        at: u64,
        i: <Self::Insns as Insns>::Insn,
        after: Option<&<Self::Insns as Insns>::Insn>,
    ) -> Lowered;

    fn valid(&self) -> u64;
    fn set_valid(&mut self, v: u64);
    fn dirty(&self) -> u64;
    fn set_dirty(&mut self, d: u64);
    fn known(&self) -> Self::Known;
    fn set_known(&mut self, k: Self::Known);
    fn forget_known(&mut self) {
        self.set_known(Self::Known::default());
    }
    /// What is known of the flags on a way out of the code being emitted.
    fn known_on_edge(&self) -> Self::Known {
        self.known()
    }
    /// Load the locals of `bits` that are not valid.
    fn load(&mut self, bits: u64);
    /// Store the locals of `bits` to the context block.
    fn store_bits(&mut self, bits: u64);
    /// Store every dirty local.
    fn sync(&mut self);
    /// The slot of the unit of a direct callee or branch target outside the function, and the address its code was
    /// translated at.
    fn slot_for(&mut self, t: u64) -> Option<(u32, u64)>;

    /// How many of the `KEEPABLE` registers stay in locals from block to block in this unit (the ones its
    /// instructions touch most); None: every register may.
    fn keep(&self, _user: bool) -> Option<usize> {
        None
    }

    /// The instruction set plans the stack of user units (`crate::stack`): where.
    const STACK: Option<StackPlace> = None;
    /// What the instruction does with the stack pointer (for the plan).
    fn stack_use(&self, _at: u64, _i: &<Self::Insns as Insns>::Insn) -> crate::stack::StackUse {
        crate::stack::StackUse {
            spans: Vec::new(),
            change: crate::stack::Change::Refuse,
        }
    }
    /// The unit has this plan: the accesses inside its window are made directly (the instruction set's).
    fn set_plan(&mut self, _plan: crate::stack::Plan) {}
    /// The unit's plan, if it has one: how far below and above the stack pointer at an entry its window lies.
    fn window(&self) -> Option<(i64, i64)> {
        None
    }
    /// The offset, in the vCPU's block, of the table of remembered translations of user code.
    fn user_tlb(&self) -> u64 {
        crate::layout::TLB_OFF + crate::layout::TLB_BYTES
    }
    /// The unit's entries are final: its stack plan, for a user unit of an instruction set that plans.
    fn plan(&mut self, unit: &Unit<<Self::Insns as Insns>::Insn>, user: bool) {
        let Some(place) = Self::STACK else { return };
        if !user || (unit.has_indirect_jump && !place.with_tables) {
            return;
        }
        if let Some(p) = crate::stack::plan(
            self.insns(),
            unit,
            &|a, i| self.stack_use(a, i),
            place.call_push,
        ) {
            self.set_plan(p);
        }
    }
    /// The prologue has taken the entry, the delta and the program counter: the one stack check of this activation.
    /// The stack pointer (in the context: nothing is in the locals yet) minus `below` and plus `above` bound every
    /// address the unit forms from it and a constant; if both ends are in one page and that page is remembered as
    /// writable, its place is kept for the whole activation.
    fn prologue(&mut self) {
        let (Some(place), Some((below, above))) = (Self::STACK, self.window()) else {
            return;
        };
        let a = self.places.t64;
        let e = self.places.t32;
        self.ctx_load64(place.sp);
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
        self.e(W::I32Const(12 - crate::layout::TLB_ENTRY_SHIFT as i32));
        self.e(W::I32ShrU);
        self.e(W::I32Const(
            ((crate::layout::TLB_SIZE as i32) - 1) << crate::layout::TLB_ENTRY_SHIFT,
        ));
        self.e(W::I32And);
        let c = self.ctx_plus();
        let tlb = self.user_tlb();
        self.e(W::LocalTee(e));
        self.e(W::I64Load(ma(c + tlb + 8, 3)));
        self.e(W::I64Eq);
        self.e(W::I32And);
        self.e(W::If(BlockType::Empty));
        self.e(W::LocalGet(e));
        self.e(W::I64Load(ma(c + tlb + 16, 3)));
        self.e(W::LocalSet(place.sdelta));
        self.e(W::I32Const(1));
        self.e(W::LocalSet(place.sok));
        self.e(W::Else);
        self.e(W::End);
    }
    /// The way from block `from` to the code at `to` is about to be emitted.
    fn edge(&mut self, _from: usize, _to: u64) {}
    /// A call to another unit is about to be made (the locals are stored): the stack pointer as the callee begins,
    /// when the unit has a plan.
    fn call_begins(&mut self) -> Option<u32> {
        let place = Self::STACK?;
        self.window()?;
        let t = self.t64();
        self.ctx_load64(place.sp);
        self.e(W::LocalSet(t));
        Some(t)
    }
    /// The callee came back to the address after the call. If it did not leave the stack pointer where a return
    /// leaves it, what the plan says about the stack no longer holds for this activation: from here on every stack
    /// access is looked up as any other.
    fn call_returned(&mut self, kept: Option<u32>) {
        let (Some(t), Some(place)) = (kept, Self::STACK) else {
            return;
        };
        self.ctx_load64(place.sp);
        self.e(W::LocalGet(t));
        self.e(W::I64Const(place.call_push));
        self.e(W::I64Add);
        self.e(W::I64Ne);
        self.e(W::If(BlockType::Empty));
        self.e(W::I32Const(0));
        self.e(W::LocalSet(place.sok));
        self.e(W::End);
    }
    /// An entry index read from a table of the unit is in local `l`, about to be continued at.
    fn entry_from_table(&mut self, _l: u32) {}
    /// The instruction is a jump through one of the guest's tables read when the unit was translated (`gotos`, in
    /// the order of their cells after the table of entries): which table, and the guest's index into it.
    fn table_jump(
        &mut self,
        _at: u64,
        _i: &<Self::Insns as Insns>::Insn,
        _gotos: &[u64],
    ) -> Option<(usize, TV)> {
        None
    }

    /// Leave the unit: the dispatcher (or the calling unit) continues at `pc`, with this status and reason.
    /// (Measured: one shared epilogue for the rare exits, writing the locals named by a mask, made the code a
    /// quarter smaller and the Python workload 2.5 s slower: every register's local is then live at every such exit.
    /// Each exit writes what is dirty where it is.)
    fn exit(&mut self, pc: TV, status: u32, why: u32) {
        let l = Self::LOCALS;
        let dirty = self.dirty();
        if let Some(k) = self.frames.iter().rposition(|f| *f == Frame::Shared(dirty)) {
            self.shared_used.push(k);
            self.push(pc);
            self.e(W::LocalSet(l.pc));
            self.e(W::I32Const(status as i32));
            self.e(W::LocalSet(l.status));
            self.e(W::I32Const(why as i32));
            self.e(W::LocalSet(l.why));
            let d = self.depth_of(k);
            self.e(W::Br(d));
            return;
        }
        self.store_bits(dirty);
        self.ctx_addr();
        self.e(W::I32Const(why as i32));
        self.e(W::I32Store(ma(ctx::WHY, 2)));
        self.push(pc);
        self.e(W::LocalSet(l.pc));
        self.e(W::I32Const(status as i32));
        self.e(W::LocalSet(l.status));
        let k = self
            .frames
            .iter()
            .position(|f| *f == Frame::Exit)
            .expect("exit frame");
        let d = self.depth_of(k);
        self.e(W::Br(d));
    }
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
    /// (2026-11-24) the block `tree` is asked for next is entered only from where the emission is now: what is
    /// known of the flags carries over
    carry_in: bool,
    /// (2026-11-24) per merge block: the blocks whose branches to it have been emitted, and what is known of the
    /// flags on all of them (nothing once two disagree or one knows nothing)
    edge_known: HashMap<usize, (Vec<usize>, E::Known)>,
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
    /// offset, in the vCPU's block, of the table of indirect call targets for this unit's privilege level
    calls: u64,
    /// for each block (and the head): which locals are valid and which are dirty when it is entered. Every way
    /// into a block brings the locals to this state first.
    ins: &'u [(u64, u64)],
    /// The guest's tables the unit jumps through, in the order of their cells after the table of entries
    gotos: &'u [u64],
}

impl<'u, E: Lowering> Body<'u, E> {
    /// The branch depth of the innermost open frame `f`.
    fn frame(&self, f: Frame) -> u32 {
        self.em
            .depth_of(self.em.frames.iter().rposition(|x| *x == f).expect("frame"))
    }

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
            self.em.set_valid(self.ins[x].0);
            self.em.set_dirty(self.ins[x].1);
            // what is known of the flags holds only if the block before is the only way here, or (2026-11-24) if
            // this is a merge block, no loop header and no entry, every forward way into it has been emitted (all
            // are inside the block that it follows), and all of them know the same
            if !std::mem::take(&mut carry_known) {
                self.em.forget_known();
                if self.shape.merge[x]
                    && !header
                    && x != self.root
                    && self.unit.entry_index(self.unit.blocks[x].start).is_none()
                    && let Some((seen, k)) = self.edge_known.get(&x)
                {
                    let all = (0..self.root).all(|b| {
                        !self.succ[b].contains(&x)
                            || self.shape.cut.contains(&(b, x))
                            || self.shape.rpo[b] == usize::MAX
                            || self.shape.rpo[b] >= self.shape.rpo[x]
                            || seen.contains(&b)
                    });
                    if all {
                        let k = *k;
                        self.em.set_known(k);
                    }
                }
            }
            if header {
                self.em.open(W::Loop(BlockType::Empty), Frame::Loop(x));
                if x != self.root {
                    let at = self.unit.blocks[x].start;
                    self.em.attention_check(at);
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
        self.em.edge(x, target);
        let t = match self.unit.index.get(&target) {
            Some(&t)
                if self.succ[x].contains(&t)
                    && !self.shape.cut.contains(&(x, t))
                    && self.shape.rpo[t] != usize::MAX =>
            {
                t
            }
            _ => {
                // code of this function that had not run when it was translated: the unit leaves, naming itself,
                // and the dispatcher translates it again with the place once it runs (the stage runs it until then)
                if self.unit.cold.contains(&target) {
                    let l = E::LOCALS;
                    self.em.ctx_addr();
                    self.em.e(W::I32Const(self.slot as i32 + 1));
                    self.em.e(W::I32Store(ma(ctx::JSLOT, 2)));
                    self.em.ctx_addr();
                    self.em.e(W::LocalGet(l.delta));
                    self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
                    self.em.exit(TV::A(target), EXITED, why::COLD);
                    return None;
                }
                match self.unit.entry_index(target) {
                    // another entry of this function: through the head, staying inside
                    Some(k) => {
                        self.em.attention_check(target);
                        self.to_entry(k);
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
            // (what is known of the flags on this way into the merge block)
            let here = self.em.known_on_edge();
            let e = self
                .edge_known
                .entry(t)
                .or_insert_with(|| (Vec::new(), here));
            if !e.0.contains(&x) {
                e.0.push(x);
            }
            if e.1 != here {
                e.1 = E::Known::default();
            }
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
        let load = valid & !self.em.valid();
        self.em.load(load);
        let store = self.em.dirty() & !dirty;
        self.em.store_bits(store);
    }

    /// Continue at entry `k` of this unit: back to the head.
    fn to_entry(&mut self, k: u32) {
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
        let l = E::LOCALS;
        let slot = self.em.t32();
        self.em.e(W::LocalSet(slot));
        self.em.calls += 1;
        self.em.sync();
        let kept = self.em.call_begins();
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(E::PC, 3)));
        self.em.ctx_addr();
        self.em.e(W::I32Const(0));
        self.em.e(W::I32Store(ma(ctx::ENTRY, 2)));
        self.em.e(W::LocalGet(slot));
        self.em.e(W::CallIndirect {
            type_index: 0,
            table_index: 0,
        });
        self.em.e(W::LocalSet(l.e));
        // the callee may have written anything
        self.em.set_valid(0);
        self.em.forget_known();
        // the callee left for the dispatcher, or returned somewhere else than after the call
        self.em.e(W::LocalGet(l.e));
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
        self.em.call_returned(kept);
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
        self.em.e(W::LocalGet(E::LOCALS.delta));
        self.em.e(W::I64Const(target.wrapping_sub(orig) as i64));
        self.em.e(W::I64Add);
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
    }

    /// The tail call to the unit whose table index is on the stack.
    fn tail_call_slot(&mut self, target: TV) {
        let index = self.em.t32();
        self.em.e(W::LocalSet(index));
        let dirty = self.em.dirty();
        self.em.store_bits(dirty);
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
        self.em.e(W::ReturnCallIndirect {
            type_index: 0,
            table_index: 0,
        });
    }

    /// Leaves in the local `e` the table index of the unit for the function at `v`, or a negative number if there
    /// is none now: from the table of call targets, or from the runtime (which fills the table).
    fn unit_index(&mut self, v: TV) {
        let le = E::LOCALS.e;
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
        self.em.e(W::LocalSet(le));
        // (where the callee's code is now; on a miss the runtime writes it)
        self.em.ctx_addr();
        self.em.e(W::LocalGet(k));
        self.em.e(W::I64Load(ma(c + self.calls + 16, 3)));
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
        self.em.e(W::Else);
        self.em.push(v);
        self.em.e(W::Call(E::F_SLOT));
        self.em.e(W::LocalTee(le));
        self.em.e(W::I32Const(0));
        self.em.e(W::I32GeS);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        self.em.e(W::LocalGet(le));
        self.em.e(W::I32Const(self.tbase as i32));
        self.em.e(W::I32Add);
        self.em.e(W::LocalSet(le));
        self.em.close();
        self.em.close();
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
            // is known of the flags here holds there. It was forgotten: the conditions there then called the runtime
            // for the flags. Counted, Go at 16 processors on x86-64: 15.8 G such calls in a run, 85% of them of a
            // record of a kind translated code computes itself (sub, add, logic).
            self.carry_in = !self.shape.loop_header[t];
            self.tree(t);
        }
    }

    /// The instruction at the program counter is run by the reference.
    fn interp_exit(&mut self, at: u64) {
        self.interp_exit_for(at, step::REFERENCE);
    }

    /// The same, saying what the instruction is (the dispatcher may run it itself: `step`).
    fn interp_exit_for(&mut self, at: u64, kind: u32) {
        self.em.interp_exits += 1;
        self.em.ctx_addr();
        self.em.e(W::I32Const(kind as i32));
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
                // (after a call nothing is written yet: the chain ends here)
                break;
            }
            d |= fx.defs;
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
        // An exit of the chain writes its part only if some place branches to it or to one after it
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
                self.em
                    .store_bits(masks[k] & !if k > 0 { masks[k - 1] } else { 0 });
            }
        }
        if used.is_some() {
            self.em.ctx_addr();
            self.em.e(W::LocalGet(E::LOCALS.why));
            self.em.e(W::I32Store(ma(ctx::WHY, 2)));
            let k = self
                .em
                .frames
                .iter()
                .position(|f| *f == Frame::Exit)
                .expect("exit frame");
            let d = self.em.depth_of(k);
            self.em.e(W::Br(d));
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
        let l = E::LOCALS;
        let blk = &self.unit.blocks[x];
        self.em.set_valid(self.ins[x].0);
        self.em.set_dirty(self.ins[x].1);
        let mut block_stored = false;
        let n_insns = blk.insns.len();
        for (n, (here, i)) in blk.insns.iter().enumerate() {
            let (here, i) = (*here, *i);
            if self.em.over {
                return None;
            }
            // A jump through a table of the guest that was read at translation: the guest's own index gives the
            // entry (no read of the guest's table, no search by address); anything else goes the usual way
            if let Some(table) = self.table
                && let Some((no, idx)) = self.em.table_jump(here, &i, self.gotos)
            {
                self.em.sync();
                self.em.attention_check(here);
                self.em.open(W::Block(BlockType::Empty), Frame::Inner);
                self.em.e(W::LocalGet(l.leave));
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
                self.em.e(W::LocalTee(l.e));
                self.em.e(W::I32Const(-1));
                self.em.e(W::I32Ne);
                self.em.open(W::If(BlockType::Empty), Frame::Inner);
                self.em.entry_from_table(l.e);
                self.em.e(W::LocalGet(l.e));
                self.em.e(W::LocalSet(l.entry));
                let d = self.frame(Frame::Loop(self.root));
                self.em.e(W::Br(d));
                self.em.close();
                self.em.close();
                self.em.close();
            }
            let last = n + 1 == n_insns;
            let next = self.em.insns().next(here, &i);
            if self.em.terminal(here, &i) {
                let kind = self.em.reference_kind(here, &i);
                self.interp_exit_for(here, kind);
                return None;
            }
            let flow = match self.em.lower(here, i, blk.insns.get(n + 1).map(|(_, j)| j)) {
                Lowered::Flow(f) => f,
                Lowered::Plain => {
                    if last {
                        return self.tail(x, next, tail);
                    }
                    continue;
                }
                Lowered::Reference => {
                    self.interp_exit(here);
                    return None;
                }
            };
            // Code that was written is looked at where control is transferred (the processor's rule: new code is
            // seen at the next branch): once, at the end of a block that stored.
            block_stored |= self.em.has_store;
            let leave_to = |b: &mut Self, pc: TV| {
                if block_stored && last {
                    b.em.e(W::LocalGet(l.leave));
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
                    // (a condition known here still looks for written code first, as every other transfer does: it
                    // may go into translated code of a page the block has just written)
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
                            self.em.e(W::LocalGet(l.leave));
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
                    self.em.e(W::LocalGet(l.e));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32LtS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.call_exit(v, 1);
                    self.em.close();
                    self.em.e(W::LocalGet(l.e));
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
                    self.em.e(W::LocalGet(l.e));
                    self.em.e(W::I32Const(0));
                    self.em.e(W::I32GeS);
                    self.em.open(W::If(BlockType::Empty), Frame::Inner);
                    self.em.e(W::LocalGet(l.e));
                    self.tail_call_slot(v);
                    self.em.close();
                    // a place in this function that is not an entry yet (the dispatcher learns it), or code with no
                    // unit
                    self.em.ctx_addr();
                    self.em.e(W::I32Const(self.slot as i32 + 1));
                    self.em.e(W::I32Store(ma(ctx::JSLOT, 2)));
                    self.em.ctx_addr();
                    self.em.e(W::LocalGet(l.delta));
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
        let at = self.em.t32();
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
        self.em.e(W::LocalTee(l.e));
        self.em.e(W::LocalGet(off));
        self.em.e(W::I32WrapI64);
        self.em.e(W::I32Eq);
        self.em.open(W::If(BlockType::Empty), Frame::Inner);
        self.em.e(W::LocalGet(at));
        self.em.e(W::I32Load(ma(4, 2)));
        self.em.e(W::LocalSet(l.entry));
        self.em.entry_from_table(l.entry);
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

/// The `keep` registers of `KEEPABLE` the unit's instructions touch most.
fn kept<E: Lowering>(em: &E, unit: &Unit<<E::Insns as Insns>::Insn>, keep: usize) -> u64 {
    let mut n = [0u32; 64];
    for b in &unit.blocks {
        for (a, i) in b.insns.iter().take_while(|(a, i)| !em.terminal(*a, i)) {
            let t = em.effect(*a, i).touched & E::KEEPABLE;
            for (r, c) in n.iter_mut().enumerate() {
                *c += (t >> r) as u32 & 1;
            }
        }
    }
    let mut order: Vec<usize> = (0..64).filter(|&r| n[r] > 0).collect();
    order.sort_by_key(|&r| std::cmp::Reverse(n[r]));
    order.into_iter().take(keep).fold(0, |m, r| m | 1 << r)
}

/// Where a unit's function goes and runs.
pub struct Placement<'a> {
    /// this unit's slot, and the table index of slot 0
    pub slot: u32,
    pub tbase: u32,
    /// the unit's table of entries by address, if it has indirect jumps
    pub table: Option<EntryTable>,
    /// the code runs at the lower privilege level (its own tables of translations and call targets)
    pub user: bool,
    /// the guest's tables the unit jumps through, read when it was translated (their cells follow the table of
    /// entries)
    pub gotos: &'a [u64],
}

/// A unit's function, made: its body (the declaration of its locals, then its code) as a module's code section takes
/// it, its branch hints (offset from the start of the body, value), its name, one more than the largest kind of glue
/// function it calls (0: none). Bodies are put together into a module by `wasm::units_module`.
pub struct Emitted {
    pub body: Vec<u8>,
    /// the translation was cut short (the code grew past the bound): it is not to be used
    pub over: bool,
    pub hints: Vec<(u32, u8)>,
    pub name: String,
    /// the kinds of glue function it calls (sorted), and where in the body each call names its type, with its kind
    pub glue: Vec<u32>,
    pub glue_at: Vec<(u32, u32)>,
    pub calls: u32,
    pub interp_exits: u32,
}

/// The function of a unit: a prologue (it runs only if it was verified in this mapping epoch, with its code where
/// the caller says it is now, nothing asks for attention, and the nesting of calls is not too deep; otherwise it
/// leaves at once, the context untouched), the head that branches to the entry asked for, the guest code's blocks,
/// the exits, the epilogue. Entries may be added to the unit (targets of edges that go through the head).
pub fn assemble<E: Lowering>(
    em: E,
    unit: &mut Unit<<E::Insns as Insns>::Insn>,
    p: Placement,
) -> Emitted {
    use wasm_encoder::Function;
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
    let mut ins = entry_states(&em, unit, &succ, &shp, root);
    if let Some(keep) = em.keep(p.user) {
        // Registers not kept are in locals only within a block (read from the context block at their first use in
        // it, written back at its end): between blocks no value of theirs is alive, so the machine registers are
        // free for what lives through the whole activation. The kept ones stay in locals from block to block
        // (written back only where nothing may stay in a local: calls, exits, fault paths, entries).
        let mask = !E::KEEPABLE | kept(&em, unit, keep);
        for s in ins.iter_mut() {
            s.0 &= mask;
            s.1 &= mask;
        }
    }
    let ins = ins;
    let mut em = em;
    em.plan(unit, p.user);
    let mut b = Body {
        carry_in: false,
        edge_known: HashMap::new(),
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
        gotos: p.gotos,
    };

    // prologue: run only if verified in this mapping epoch, nothing asks for attention, and not nested too deep
    // (in each case the context is untouched and the program counter in it is where to continue)
    let l = E::LOCALS;
    let em = &mut b.em;
    let cell = CELLS_OFF + p.slot as u64 * CELL_BYTES;
    em.e(W::GlobalGet(0));
    em.e(W::LocalSet(l.ctx));
    em.ctx_addr();
    em.e(W::I32Load(ma(cell, 2)));
    em.ctx_load32(if p.user { ctx::EPOCH } else { ctx::EPOCH_K });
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
    let at = em.code.len() as u32;
    em.hints.push((at, 0));
    em.e(W::If(BlockType::Empty));
    em.ctx_addr();
    em.e(W::I32Const(why::NOT_RUN as i32));
    em.e(W::I32Store(ma(ctx::WHY, 2)));
    em.e(W::I32Const(EXITED as i32));
    em.e(W::Return);
    em.e(W::End);
    // Past the first check only this vCPU runs the unit (a thread that compiles ahead has left above, with a block
    // of its own): from here the block is reached through the constant
    em.konst = em.cbase != 0;
    // the unit ran (the vCPU looks at the mark now and then: a module none of whose units ran for a while is let go)
    em.ctx_addr();
    em.e(W::I32Const(1));
    em.e(W::I32Store8(ma(cell + CELL_USED, 0)));
    em.ctx_addr();
    em.ctx_load32(ctx::DEPTH);
    em.e(W::I32Const(1));
    em.e(W::I32Add);
    em.e(W::I32Store(ma(ctx::DEPTH, 2)));
    em.ctx_addr();
    em.e(W::I32Const(0));
    em.e(W::I32Store(ma(ctx::CALLT, 2)));
    em.ctx_load32(ctx::ENTRY);
    em.e(W::LocalSet(l.entry));
    em.ctx_load64(ctx::DELTA);
    em.e(W::LocalSet(l.delta));
    // if the entry index is not one of this unit's: leave as we came (the program counter in the context is where to
    // continue)
    em.ctx_load64(E::PC);
    em.e(W::LocalSet(l.pc));
    em.e(W::I32Const(EXITED as i32));
    em.e(W::LocalSet(l.status));
    em.ctx_addr();
    em.e(W::I32Const(why::NOT_RUN as i32));
    em.e(W::I32Store(ma(ctx::WHY, 2)));
    em.prologue();
    em.open(W::Block(BlockType::Empty), Frame::Exit);
    b.tree(root);
    let em = &mut b.em;
    em.e(W::Unreachable);
    em.close();
    // epilogue (every exit has stored what was written)
    em.ctx_addr();
    em.e(W::LocalGet(l.pc));
    em.e(W::I64Store(ma(E::PC, 3)));
    em.ctx_addr();
    em.ctx_load32(ctx::DEPTH);
    em.e(W::I32Const(1));
    em.e(W::I32Sub);
    em.e(W::I32Store(ma(ctx::DEPTH, 2)));
    em.e(W::LocalGet(l.status));
    em.e(W::End);

    // Only the locals the unit's code names are declared. The code was written with the instruction set's fixed
    // numbering; the bytes that name a local are renumbered here.
    let kinds: Vec<ValType> = E::LOCAL_KINDS
        .iter()
        .flat_map(|&(n, t)| std::iter::repeat_n(t, n as usize))
        .collect();
    assert!(kinds.len() < 128);
    let base: &mut Base = &mut b.em;
    let mut used = [false; 128];
    for &p in &base.local_at {
        used[base.code[p as usize] as usize] = true;
    }
    let mut renumbered = [0u8; 128];
    let mut declared: Vec<(u32, ValType)> = Vec::new();
    let mut next = 0u8;
    for t in [ValType::I64, ValType::I32, ValType::V128, ValType::F64] {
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
    for &p in &base.local_at {
        let old = base.code[p as usize];
        base.code[p as usize] = renumbered[old as usize];
    }
    let mut f = Function::new(declared);
    // hint offsets count from the start of the body, the declaration of the locals included
    let locals_len = f.byte_len() as u32;
    let hints: Vec<(u32, u8)> = base
        .hints
        .iter()
        .map(|&(at, v)| (locals_len + at, v))
        .collect();
    f.raw(base.code.iter().copied());
    Emitted {
        body: f.into_raw_body(),
        over: base.over,
        hints,
        // the function is named after the guest address of the unit's entry (as translated): V8 passes the name on to
        // profilers, which is how a sample in translated code is traced back to the guest's function
        name: format!("g{:x}", unit.entry),
        glue: {
            let mut k = base.glue_types.clone();
            k.sort_unstable();
            k
        },
        glue_at: base
            .glue_at
            .iter()
            .map(|&(at, k)| (locals_len + at, k))
            .collect(),
        calls: base.calls,
        interp_exits: base.interp_exits,
    }
}
