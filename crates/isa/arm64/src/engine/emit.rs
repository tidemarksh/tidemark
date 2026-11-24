//! A unit as a wasm function (arm64), of the same kind as x86's (`tm_isa_x86_64::engine::emit`).
//!
//! X0..X30, the stack pointer in use and the record of the last flag-setting operation live in wasm locals for the
//! whole activation of the unit; they are written to the context block only where someone else must see them: at
//! a call to another unit and when the unit leaves. The meaning of each instruction is `crate::sem`, run on this
//! emitter as its `Ops` backend: what it computes becomes wasm. Control flow inside the unit is structured wasm
//! control flow ([`tm_engine::shape`]).
//!
//! The flags are not computed where they are set: the record (`rt::fk`: an addition, a subtraction or a logical
//! result, with its operands) is, and a condition right after a comparison is a wasm comparison of its operands.

use wasm_encoder::{BlockType, Encode, Instruction as W, ValType};

use super::probe::{ALL, FLAGS, Kind, SP, SysOp, SysSrc, probe, sys_op};
use super::rt::{
    CALLS, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF, TLB_BYTES, TLB_OFF, ctx, fk, why,
};
use super::unit::{Shape, Unit, shape, successors};
use crate::mem::Priv;
use crate::ops::{Barrier, Bin, Cmp, Flow, Ops, Un, W as Width};
use tm_engine::host::{EXITED, RETURNED};
use tm_engine::wasm::{HeadLocals, Sink, ma};

pub use tm_engine::shape::EntryTable;

// locals: i64
const L_X: u32 = 0;
const L_SP: u32 = 31;
const L_FA: u32 = 32;
const L_FB: u32 = 33;
const L_FR: u32 = 34;
/// the PC to leave in the context block
const L_PC: u32 = 35;
/// where the unit's code is mapped now, minus where it was when it was translated
const L_DELTA: u32 = 36;
const T64: u32 = 37;
/// (Almost every instruction needs a handful of temporaries; one that needs more is left to the reference. Each
/// local costs the compiler's first tier at every join of control flow, used or not.)
const N64: u32 = 24;
// locals: i32
const L_FK: u32 = T64 + N64;
const L_STATUS: u32 = L_FK + 1;
const L_LEAVE: u32 = L_FK + 2;
const L_E: u32 = L_FK + 3;
/// which entry of the unit to continue at
const L_ENTRY: u32 = L_FK + 4;
/// set before a branch to a shared exit: why the unit is left
const L_WHY: u32 = L_FK + 5;
/// the start of this vCPU's block in linear memory
const L_CTX: u32 = L_FK + 6;
const T32: u32 = L_FK + 7;
const N32: u32 = 12;
const LOCALS: [(u32, ValType); 2] = [(T64 + N64, ValType::I64), (7 + N32, ValType::I32)];

// imported functions (after them comes the unit's own function)
const F_LOAD: u32 = 0;
const F_STORE: u32 = 1;
const F_FLAGS: u32 = 2;
const F_SLOT: u32 = 3;
const F_LDX: u32 = 4;
const F_STX: u32 = 5;
const F_CLREX: u32 = 6;
const F_MULH: u32 = 7;
const F_DCZVA: u32 = 8;
const F_MRS: u32 = 9;
const F_DAIF: u32 = 10;
const F_FP: u32 = 11;
const F_MSR: u32 = 12;

/// Names, parameters and results of the runtime functions a unit imports (module "rt"), in order (`rt.rs`'s
/// `rta_*`).
pub const RT_IMPORTS: [(&str, &[ValType], &[ValType]); 13] = {
    use ValType::{I32, I64};
    [
        ("load", &[I64, I32], &[I64]),
        ("store", &[I64, I32, I64], &[]),
        ("flags", &[I32, I64, I64, I64], &[I64]),
        ("slot", &[I64], &[I32]),
        ("ldx", &[I64, I32], &[I64]),
        ("stx", &[I64, I32, I64, I64], &[I32]),
        ("clrex", &[], &[]),
        ("mulh", &[I64, I64, I32], &[I64]),
        ("dczva", &[I64], &[]),
        ("mrs", &[I32], &[I64]),
        ("daif", &[I32, I64], &[]),
        ("fp", &[I32, I64], &[]),
        ("msr", &[I32, I64], &[]),
    ]
};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// the block around the whole body: leaving the unit branches to its end
    Exit,
    /// a block whose end is an exit that writes exactly these locals to the context block
    Shared(u64),
    Loop(usize),
    /// a block whose end is where this block of the unit starts
    Followed(usize),
    /// control flow inside one instruction, or the arm of a conditional branch
    Inner,
}

fn add_kind(w: Width) -> u32 {
    if w == Width::W32 {
        fk::ADD32
    } else {
        fk::ADD64
    }
}
fn sub_kind(w: Width) -> u32 {
    if w == Width::W32 {
        fk::SUB32
    } else {
        fk::SUB64
    }
}
fn logic_kind(w: Width) -> u32 {
    if w == Width::W32 {
        fk::LOGIC32
    } else {
        fk::LOGIC64
    }
}
/// The width of a record of this kind.
fn kind_width(k: u32) -> Width {
    match k {
        fk::ADD32 | fk::SUB32 | fk::LOGIC32 => Width::W32,
        _ => Width::W64,
    }
}

pub struct Emitter<'a> {
    code: Vec<u8>,
    /// branch hints: (offset in `code` of an `if`, 1 = likely taken, 0 = unlikely)
    hints: Vec<(u32, u8)>,
    /// offset, in the vCPU's block, of the table of remembered translations for this unit's level
    tlb: u64,
    /// the same for EL0's accesses (LDTR, STTR)
    tlb_el0: u64,
    /// what is known, where code is being emitted, of the flags record in the locals: its kind
    known: Option<u32>,
    /// Which locals hold the current value (bits 0..30: X0..X30; `SP`; `FLAGS`: the flags record), and which of
    /// those are newer than the context block. A register is loaded from the context when it is first used, and
    /// written back only if it was written.
    valid: u64,
    dirty: u64,
    frames: Vec<Frame>,
    n64: u32,
    n32: u32,
    /// the instruction being translated does something this engine does not translate
    unsupported: bool,
    cur_ip: u64,
    /// the instruction being translated
    cur_insn: u32,
    has_store: bool,
    /// the value last made as the complement of another of this width (SUBS is `a + !b + 1`): (complement, of)
    not: Option<(TV, TV, Width)>,
    slot_for: &'a mut dyn FnMut(u64) -> Option<(u32, u64)>,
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
    /// The value as an i32 (its low 32 bits) or an i64, by the width.
    fn push_w(&mut self, v: TV, w: Width) {
        match (v, w) {
            (TV::C(c), Width::W32) => self.e(W::I32Const(c as i32)),
            (_, Width::W32) => {
                self.push(v);
                self.e(W::I32WrapI64);
            }
            _ => self.push(v),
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
    /// pop a value of the width (an i32 is zero-extended) into a fresh i64 temporary
    fn set_w(&mut self, w: Width) -> TV {
        if w == Width::W32 {
            self.e(W::I64ExtendI32U);
        }
        self.set64()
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
    /// An `if` whose condition is almost always true (`likely`) or almost never.
    fn open_if(&mut self, likely: bool) {
        self.hints.push((self.code.len() as u32, likely as u8));
        self.open(W::If(BlockType::Empty), Frame::Inner);
    }
    fn close(&mut self) {
        self.e(W::End);
        self.frames.pop();
    }

    /// Leave the unit: the dispatcher (or the calling unit) continues at `pc`.
    fn exit(&mut self, pc: TV, status: u32, reason: u32) {
        if let Some(k) = self
            .frames
            .iter()
            .rposition(|f| *f == Frame::Shared(self.dirty))
        {
            self.push(pc);
            self.e(W::LocalSet(L_PC));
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
        self.push(pc);
        self.e(W::LocalSet(L_PC));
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
    /// The instruction is left to the reference after all (a case it is rare in): leave in front of it. (Nothing
    /// of the guest's state has been written by it yet: the meaning does every check and access first.)
    fn bail(&mut self) {
        self.ctx_addr();
        self.e(W::I32Const(1));
        self.e(W::I32Store(ma(ctx::STEP, 2)));
        self.exit(TV::A(self.cur_ip), EXITED, why::REFERENCE);
    }
    /// Load these locals from the context block.
    fn load_bits(&mut self, bits: u64) {
        for r in 0..31u64 {
            if bits & (1 << r) != 0 {
                self.ctx_load64(ctx::X + 8 * r);
                self.e(W::LocalSet(L_X + r as u32));
            }
        }
        if bits & SP != 0 {
            self.ctx_load64(ctx::SP);
            self.e(W::LocalSet(L_SP));
        }
        if bits & FLAGS != 0 {
            self.ctx_load32(ctx::FK);
            self.e(W::LocalSet(L_FK));
            for (l, off) in [(L_FA, ctx::FA), (L_FB, ctx::FB), (L_FR, ctx::FR)] {
                self.ctx_load64(off);
                self.e(W::LocalSet(l));
            }
            self.known = None;
        }
        self.valid |= bits;
    }
    /// Write these locals to the context block.
    fn store_bits(&mut self, bits: u64) {
        for r in 0..31u64 {
            if bits & (1 << r) != 0 {
                self.ctx_addr();
                self.e(W::LocalGet(L_X + r as u32));
                self.e(W::I64Store(ma(ctx::X + 8 * r, 3)));
            }
        }
        if bits & SP != 0 {
            self.ctx_addr();
            self.e(W::LocalGet(L_SP));
            self.e(W::I64Store(ma(ctx::SP, 3)));
        }
        if bits & FLAGS != 0 {
            self.ctx_addr();
            self.e(W::LocalGet(L_FK));
            self.e(W::I32Store(ma(ctx::FK, 2)));
            for (l, off) in [(L_FA, ctx::FA), (L_FB, ctx::FB), (L_FR, ctx::FR)] {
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
    fn need(&mut self, bits: u64) {
        let missing = bits & !self.valid;
        if missing != 0 {
            self.load_bits(missing);
        }
    }
    /// The locals in `bits` are being written.
    fn def(&mut self, bits: u64) {
        self.valid |= bits;
        self.dirty |= bits;
    }
    fn attention_check(&mut self, at: u64) {
        self.ctx_load32(ctx::ATTN);
        self.open_if(false);
        self.exit(TV::A(at), EXITED, why::ATTENTION);
        self.close();
    }

    /// `x = ((x >> s) & m) | ((x & m) << s)` on the i64 temporary `x`.
    fn swap_step(&mut self, x: u32, s: i64, m: u64) {
        self.e(W::LocalGet(x));
        self.e(W::I64Const(s));
        self.e(W::I64ShrU);
        self.e(W::I64Const(m as i64));
        self.e(W::I64And);
        self.e(W::LocalGet(x));
        self.e(W::I64Const(m as i64));
        self.e(W::I64And);
        self.e(W::I64Const(s));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        self.e(W::LocalSet(x));
    }

    /// The flags record becomes: `kind` with these operands and result.
    fn set_record(&mut self, kind: u32, a: TV, b: TV, r: TV) {
        self.e(W::I32Const(kind as i32));
        self.e(W::LocalSet(L_FK));
        if !matches!(kind, fk::NZCV | fk::LOGIC32 | fk::LOGIC64) {
            self.push(a);
            self.e(W::LocalSet(L_FA));
            self.push(b);
            self.e(W::LocalSet(L_FB));
        }
        self.push(r);
        self.e(W::LocalSet(L_FR));
        self.def(FLAGS);
        self.known = Some(kind);
    }

    /// Leaves on the stack whether the record's result `r` (of its width) is negative (N).
    fn rec_n(&mut self, w: Width) {
        self.push_w(TV::L(L_FR), w);
        if w == Width::W32 {
            self.e(W::I32Const(0));
            self.e(W::I32LtS);
        } else {
            self.e(W::I64Const(0));
            self.e(W::I64LtS);
        }
    }
    /// ... whether it is zero (Z)
    fn rec_z(&mut self, w: Width) {
        self.push_w(TV::L(L_FR), w);
        if w == Width::W32 {
            self.e(W::I32Eqz);
        } else {
            self.e(W::I64Eqz);
        }
    }
    /// ... the carry (C) of a record of a known addition or subtraction
    fn rec_c(&mut self, k: u32) {
        let w = kind_width(k);
        match k {
            fk::SUB32 | fk::SUB64 => {
                self.push_w(TV::L(L_FA), w);
                self.push_w(TV::L(L_FB), w);
                self.e(if w == Width::W32 {
                    W::I32GeU
                } else {
                    W::I64GeU
                });
            }
            _ => {
                self.push_w(TV::L(L_FR), w);
                self.push_w(TV::L(L_FA), w);
                self.e(if w == Width::W32 {
                    W::I32LtU
                } else {
                    W::I64LtU
                });
            }
        }
    }
    /// ... the overflow (V) of a record of a known addition or subtraction
    fn rec_v(&mut self, k: u32) {
        let w = kind_width(k);
        // subtraction: the operands have different signs and the result the sign of b; addition: the operands
        // the same sign and the result another
        self.push_w(TV::L(L_FA), w);
        if matches!(k, fk::SUB32 | fk::SUB64) {
            self.push_w(TV::L(L_FB), w);
        } else {
            self.push_w(TV::L(L_FR), w);
        }
        self.e(if w == Width::W32 {
            W::I32Xor
        } else {
            W::I64Xor
        });
        if matches!(k, fk::SUB32 | fk::SUB64) {
            self.push_w(TV::L(L_FA), w);
        } else {
            self.push_w(TV::L(L_FB), w);
        }
        self.push_w(TV::L(L_FR), w);
        if w == Width::W32 {
            self.e(W::I32Xor);
            self.e(W::I32And);
            self.e(W::I32Const(0));
            self.e(W::I32LtS);
        } else {
            self.e(W::I64Xor);
            self.e(W::I64And);
            self.e(W::I64Const(0));
            self.e(W::I64LtS);
        }
    }

    /// NZCV (bits 31..28) of the flags record, as an i64 temporary.
    fn nzcv_value(&mut self) -> TV {
        self.need(FLAGS);
        match self.known {
            Some(fk::NZCV) => {
                self.e(W::LocalGet(L_FR));
                self.set64()
            }
            Some(k) => {
                let w = kind_width(k);
                let logic = matches!(k, fk::LOGIC32 | fk::LOGIC64);
                self.rec_n(w);
                self.e(W::I64ExtendI32U);
                self.e(W::I64Const(31));
                self.e(W::I64Shl);
                self.rec_z(w);
                self.e(W::I64ExtendI32U);
                self.e(W::I64Const(30));
                self.e(W::I64Shl);
                self.e(W::I64Or);
                if !logic {
                    self.rec_c(k);
                    self.e(W::I64ExtendI32U);
                    self.e(W::I64Const(29));
                    self.e(W::I64Shl);
                    self.e(W::I64Or);
                    self.rec_v(k);
                    self.e(W::I64ExtendI32U);
                    self.e(W::I64Const(28));
                    self.e(W::I64Shl);
                    self.e(W::I64Or);
                }
                self.set64()
            }
            None => {
                for l in [L_FK, L_FA, L_FB, L_FR] {
                    self.e(W::LocalGet(l));
                }
                self.e(W::Call(F_FLAGS));
                self.set64()
            }
        }
    }

    /// Condition `cc` on NZCV in the i64 `f`.
    fn cond_of(&mut self, f: TV, cc: u32) -> TB {
        let bit = |em: &mut Self, n: i64| {
            em.push(f);
            em.e(W::I64Const(n));
            em.e(W::I64ShrU);
            em.e(W::I32WrapI64);
            em.e(W::I32Const(1));
            em.e(W::I32And);
        };
        match cc >> 1 {
            0 => bit(self, 30),
            1 => bit(self, 29),
            2 => bit(self, 31),
            3 => bit(self, 28),
            // C and not Z
            4 => {
                bit(self, 29);
                bit(self, 30);
                self.e(W::I32Eqz);
                self.e(W::I32And);
            }
            // N == V
            5 => {
                bit(self, 31);
                bit(self, 28);
                self.e(W::I32Eq);
            }
            // N == V and not Z
            _ => {
                bit(self, 31);
                bit(self, 28);
                self.e(W::I32Eq);
                bit(self, 30);
                self.e(W::I32Eqz);
                self.e(W::I32And);
            }
        }
        if cc & 1 != 0 {
            self.e(W::I32Eqz);
        }
        self.set32()
    }

    fn table_of(&self, p: Priv) -> u64 {
        if p == Priv::Unprivileged {
            self.tlb_el0
        } else {
            self.tlb
        }
    }

    /// Leaves on the stack whether the access of `size` bytes at `addr` is covered by a remembered translation
    /// (`write`: one that allows writing); the entry's offset is left in the returned local.
    fn tlb_hit(&mut self, addr: TV, size: u32, table: u64, write: bool) -> u32 {
        let e = self.t32();
        self.push(addr);
        tm_engine::wasm::tlb_last_page(self, size);
        self.push(addr);
        tm_engine::wasm::tlb_slot(self, L_CTX, e, table, write);
        e
    }
    /// The offset in linear memory of `addr`, for the entry in local `e`.
    fn tlb_address(&mut self, addr: TV, e: u32, table: u64) {
        self.push(addr);
        tm_engine::wasm::tlb_address(self, e, table);
    }
    /// An access that must be aligned and is not: left to the reference (which raises the fault).
    fn alignment(&mut self, addr: TV, size: u32) {
        if size == 1 {
            return;
        }
        if let TV::C(a) = addr {
            if a & (size as u64 - 1) != 0 {
                self.bail();
            }
            return;
        }
        self.push(addr);
        self.e(W::I32WrapI64);
        self.e(W::I32Const(size as i32 - 1));
        self.e(W::I32And);
        self.open_if(false);
        self.bail();
        self.close();
    }
    /// A floating-point or SIMD instruction: the reference runs it, called from here, on the registers in the
    /// context block (the vector registers stay in the runtime's state).
    fn fp(&mut self, i: u32) {
        self.has_store = true;
        self.sync();
        self.e(W::I32Const(i as i32));
        self.push(TV::A(self.cur_ip));
        self.e(W::Call(F_FP));
        self.after_rt();
        // (it may have written any register or the flags: they are read from the context block again)
        self.valid = 0;
        self.known = None;
    }

    /// A system instruction translated code does itself.
    fn sys(&mut self, op: SysOp) {
        match op {
            SysOp::Nop => {}
            SysOp::Mrs { rt, src } => {
                let v = match src {
                    SysSrc::Const(c) => TV::C(c),
                    SysSrc::Nzcv => self.nzcv_value(),
                    SysSrc::Runtime => {
                        self.e(W::I32Const(self.cur_insn as i32));
                        self.e(W::Call(F_MRS));
                        let v = self.set64();
                        self.after_rt();
                        v
                    }
                    SysSrc::Ctx(off) => {
                        self.ctx_load64(off);
                        self.set64()
                    }
                };
                if rt != 31 {
                    self.set_x(rt, v);
                }
            }
            SysOp::Daif { op, bits, rt } => {
                self.e(W::I32Const(op as i32));
                let v = if op == 2 {
                    if rt == 31 { TV::C(0) } else { self.x(rt) }
                } else {
                    TV::C(bits as u64)
                };
                self.push(v);
                self.e(W::Call(F_DAIF));
                // (an interrupt unmasked and pending: leave after this instruction)
                self.attention_check(self.cur_ip.wrapping_add(4));
            }
            SysOp::Msr { rt, machine } => {
                self.e(W::I32Const(self.cur_insn as i32));
                let v = if rt == 31 { TV::C(0) } else { self.x(rt) };
                self.push(v);
                self.e(W::Call(F_MSR));
                self.after_rt();
                // (an interrupt the write let through: leave after this instruction)
                if machine {
                    self.attention_check(self.cur_ip.wrapping_add(4));
                }
            }
            SysOp::DcZva { rt } => {
                self.has_store = true;
                let v = if rt == 31 { TV::C(0) } else { self.x(rt) };
                self.push(v);
                self.e(W::Call(F_DCZVA));
                self.after_rt();
            }
        }
    }
    fn flags_of(size: u32, p: Priv) -> i32 {
        (size | if p == Priv::Unprivileged { 0x100 } else { 0 }) as i32
    }
}

impl<'a> Ops for Emitter<'a> {
    type V = TV;
    type B = TB;

    fn c(&mut self, v: u64) -> TV {
        TV::C(v)
    }
    fn code_addr(&mut self, a: u64) -> TV {
        TV::A(a)
    }
    fn x(&mut self, r: u32) -> TV {
        self.need(1 << r);
        TV::L(L_X + r)
    }
    fn set_x(&mut self, r: u32, v: TV) {
        self.push(v);
        self.e(W::LocalSet(L_X + r));
        self.def(1 << r);
    }
    fn sp(&mut self) -> TV {
        self.need(SP);
        TV::L(L_SP)
    }
    fn set_sp(&mut self, v: TV) {
        self.push(v);
        self.e(W::LocalSet(L_SP));
        self.def(SP);
    }
    fn sp_base(&mut self) -> TV {
        self.need(SP);
        // (a stack pointer that is not 16-byte aligned faults when SCTLR_EL1 asks: the reference decides)
        self.e(W::LocalGet(L_SP));
        self.e(W::I32WrapI64);
        self.e(W::I32Const(15));
        self.e(W::I32And);
        self.open_if(false);
        self.bail();
        self.close();
        TV::L(L_SP)
    }

    fn bin(&mut self, op: Bin, w: Width, a: TV, b: TV) -> TV {
        if let (TV::C(x), TV::C(y)) = (a, b) {
            return TV::C(crate::exec::bin_eval(op, w, x, y));
        }
        let w32 = w == Width::W32;
        let r = match op {
            Bin::UMulH | Bin::SMulH => {
                self.push(a);
                self.push(b);
                self.e(W::I32Const((op == Bin::SMulH) as i32));
                self.e(W::Call(F_MULH));
                self.set64()
            }
            Bin::UDiv => {
                let ty = if w32 { ValType::I32 } else { ValType::I64 };
                self.push_w(b, w);
                self.e(if w32 { W::I32Eqz } else { W::I64Eqz });
                self.e(W::If(BlockType::Result(ty)));
                self.e(if w32 { W::I32Const(0) } else { W::I64Const(0) });
                self.e(W::Else);
                self.push_w(a, w);
                self.push_w(b, w);
                self.e(if w32 { W::I32DivU } else { W::I64DivU });
                self.e(W::End);
                self.set_w(w)
            }
            Bin::SDiv => {
                // by zero: 0; the most negative number by -1: itself (wasm traps on both)
                let ty = if w32 { ValType::I32 } else { ValType::I64 };
                self.push_w(b, w);
                self.e(if w32 { W::I32Eqz } else { W::I64Eqz });
                self.e(W::If(BlockType::Result(ty)));
                self.e(if w32 { W::I32Const(0) } else { W::I64Const(0) });
                self.e(W::Else);
                self.push_w(b, w);
                self.e(if w32 {
                    W::I32Const(-1)
                } else {
                    W::I64Const(-1)
                });
                self.e(if w32 { W::I32Eq } else { W::I64Eq });
                self.e(W::If(BlockType::Result(ty)));
                self.e(if w32 { W::I32Const(0) } else { W::I64Const(0) });
                self.push_w(a, w);
                self.e(if w32 { W::I32Sub } else { W::I64Sub });
                self.e(W::Else);
                self.push_w(a, w);
                self.push_w(b, w);
                self.e(if w32 { W::I32DivS } else { W::I64DivS });
                self.e(W::End);
                self.e(W::End);
                self.set_w(w)
            }
            _ => {
                self.push_w(a, w);
                self.push_w(b, w);
                self.e(match (op, w32) {
                    (Bin::Add, true) => W::I32Add,
                    (Bin::Add, false) => W::I64Add,
                    (Bin::Sub, true) => W::I32Sub,
                    (Bin::Sub, false) => W::I64Sub,
                    (Bin::And, true) => W::I32And,
                    (Bin::And, false) => W::I64And,
                    (Bin::Orr, true) => W::I32Or,
                    (Bin::Orr, false) => W::I64Or,
                    (Bin::Eor, true) => W::I32Xor,
                    (Bin::Eor, false) => W::I64Xor,
                    // (wasm takes the amount modulo the width, as the architecture does)
                    (Bin::Lsl, true) => W::I32Shl,
                    (Bin::Lsl, false) => W::I64Shl,
                    (Bin::Lsr, true) => W::I32ShrU,
                    (Bin::Lsr, false) => W::I64ShrU,
                    (Bin::Asr, true) => W::I32ShrS,
                    (Bin::Asr, false) => W::I64ShrS,
                    (Bin::Ror, true) => W::I32Rotr,
                    (Bin::Ror, false) => W::I64Rotr,
                    (Bin::Mul, true) => W::I32Mul,
                    (Bin::Mul, false) => W::I64Mul,
                    _ => unreachable!(),
                });
                self.set_w(w)
            }
        };
        if op == Bin::Eor && b == TV::C(w.mask()) {
            self.not = Some((r, a, w));
        }
        r
    }
    fn un(&mut self, op: Un, w: Width, a: TV) -> TV {
        if let TV::C(x) = a {
            return TV::C(crate::exec::un_eval(op, w, x));
        }
        let w32 = w == Width::W32;
        match op {
            Un::Clz => {
                self.push_w(a, w);
                self.e(if w32 { W::I32Clz } else { W::I64Clz });
                self.set_w(w)
            }
            Un::Cls => {
                // the leading bits equal to the sign bit, not counting it: clz((x ^ (x << 1)) | 1)
                self.push_w(a, w);
                self.push_w(a, w);
                if w32 {
                    self.e(W::I32Const(1));
                    self.e(W::I32Shl);
                    self.e(W::I32Xor);
                    self.e(W::I32Const(1));
                    self.e(W::I32Or);
                    self.e(W::I32Clz);
                } else {
                    self.e(W::I64Const(1));
                    self.e(W::I64Shl);
                    self.e(W::I64Xor);
                    self.e(W::I64Const(1));
                    self.e(W::I64Or);
                    self.e(W::I64Clz);
                }
                self.set_w(w)
            }
            _ => {
                // in an i64 holding the value of the width: swaps of bits, then of bytes, half-words and words
                let x = self.t64();
                self.push(a);
                if w32 {
                    self.e(W::I64Const(0xffff_ffff));
                    self.e(W::I64And);
                }
                self.e(W::LocalSet(x));
                if op == Un::Rbit {
                    self.swap_step(x, 1, 0x5555_5555_5555_5555);
                    self.swap_step(x, 2, 0x3333_3333_3333_3333);
                    self.swap_step(x, 4, 0x0f0f_0f0f_0f0f_0f0f);
                }
                self.swap_step(x, 8, 0x00ff_00ff_00ff_00ff);
                if op != Un::Rev16 {
                    self.swap_step(x, 16, 0x0000_ffff_0000_ffff);
                }
                if matches!(op, Un::Rev | Un::Rbit) && !w32 {
                    self.e(W::LocalGet(x));
                    self.e(W::I64Const(32));
                    self.e(W::I64Rotl);
                    self.e(W::LocalSet(x));
                }
                TV::L(x)
            }
        }
    }
    fn sext(&mut self, a: TV, bits: u32) -> TV {
        if let TV::C(x) = a {
            let s = 64 - bits;
            return TV::C((((x << s) as i64) >> s) as u64);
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
            return TB::C(match op {
                Cmp::Eq => x == y,
                Cmp::Ne => x != y,
            });
        }
        self.push(a);
        self.push(b);
        self.e(match op {
            Cmp::Eq => W::I64Eq,
            Cmp::Ne => W::I64Ne,
        });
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

    fn cond(&mut self, cc: u32) -> TB {
        if cc >= 14 {
            return TB::C(true);
        }
        self.need(FLAGS);
        let Some(k) = self.known.filter(|k| *k != fk::NZCV) else {
            let f = self.nzcv_value();
            return self.cond_of(f, cc);
        };
        let w = kind_width(k);
        let w32 = w == Width::W32;
        let (a, b) = (TV::L(L_FA), TV::L(L_FB));
        let invert = cc & 1 != 0;
        match k {
            fk::SUB32 | fk::SUB64 => {
                // a comparison of the operands
                let base = cc & !1;
                let op = match base {
                    0 => Some(if w32 { W::I32Eq } else { W::I64Eq }),
                    2 => Some(if w32 { W::I32GeU } else { W::I64GeU }),
                    8 => Some(if w32 { W::I32GtU } else { W::I64GtU }),
                    10 => Some(if w32 { W::I32GeS } else { W::I64GeS }),
                    12 => Some(if w32 { W::I32GtS } else { W::I64GtS }),
                    _ => None,
                };
                if let Some(op) = op {
                    self.push_w(a, w);
                    self.push_w(b, w);
                    self.e(op);
                } else if base == 4 {
                    self.rec_n(w);
                } else {
                    self.rec_v(k);
                }
            }
            fk::ADD32 | fk::ADD64 => match cc & !1 {
                0 => self.rec_z(w),
                2 => self.rec_c(k),
                4 => self.rec_n(w),
                6 => self.rec_v(k),
                8 => {
                    self.rec_c(k);
                    self.rec_z(w);
                    self.e(W::I32Eqz);
                    self.e(W::I32And);
                }
                10 => {
                    self.rec_n(w);
                    self.rec_v(k);
                    self.e(W::I32Eq);
                }
                _ => {
                    self.rec_n(w);
                    self.rec_v(k);
                    self.e(W::I32Eq);
                    self.rec_z(w);
                    self.e(W::I32Eqz);
                    self.e(W::I32And);
                }
            },
            // N and Z of the result, C and V clear
            _ => match cc & !1 {
                0 => self.rec_z(w),
                2 | 6 | 8 => self.e(W::I32Const(0)),
                4 => self.rec_n(w),
                10 => {
                    self.rec_n(w);
                    self.e(W::I32Eqz);
                }
                _ => {
                    // GT: not Z and not N
                    self.rec_n(w);
                    self.rec_z(w);
                    self.e(W::I32Or);
                    self.e(W::I32Eqz);
                }
            },
        }
        if invert {
            self.e(W::I32Eqz);
        }
        self.set32()
    }
    fn nzcv(&mut self) -> TV {
        self.nzcv_value()
    }
    fn set_nzcv(&mut self, v: TV) {
        let v = match v {
            TV::C(c) => TV::C(c & 0xf000_0000),
            _ => {
                self.push(v);
                self.e(W::I64Const(0xf000_0000));
                self.e(W::I64And);
                self.set64()
            }
        };
        self.set_record(fk::NZCV, TV::C(0), TV::C(0), v);
    }
    fn carry(&mut self) -> TV {
        self.need(FLAGS);
        match self.known {
            Some(fk::LOGIC32 | fk::LOGIC64) => TV::C(0),
            Some(k) if k != fk::NZCV => {
                self.rec_c(k);
                self.e(W::I64ExtendI32U);
                self.set64()
            }
            _ => {
                let f = self.nzcv_value();
                self.push(f);
                self.e(W::I64Const(29));
                self.e(W::I64ShrU);
                self.e(W::I64Const(1));
                self.e(W::I64And);
                self.set64()
            }
        }
    }
    fn add_flags(&mut self, w: Width, a: TV, b: TV, carry_in: TV) -> TV {
        match carry_in {
            TV::C(0) => {
                let r = self.bin(Bin::Add, w, a, b);
                self.set_record(add_kind(w), a, b, r);
                return r;
            }
            TV::C(1) => {
                // `a + !b + 1`: a - b, when b is known to be a complement
                let of = match b {
                    TV::C(k) => Some(TV::C(!k & w.mask())),
                    _ => self.not.filter(|n| n.0 == b && n.2 == w).map(|n| n.1),
                };
                if let Some(x) = of {
                    let r = self.bin(Bin::Sub, w, a, x);
                    self.set_record(sub_kind(w), a, x, r);
                    return r;
                }
            }
            _ => {}
        }
        // with a carry in (ADCS, SBCS): the flags are worked out here
        let m = w.mask();
        let (r, c, v) = (self.t64(), self.t64(), self.t64());
        if w == Width::W32 {
            // in 64 bits, the carry is bit 32
            self.push(a);
            self.e(W::I64Const(m as i64));
            self.e(W::I64And);
            self.push(b);
            self.e(W::I64Const(m as i64));
            self.e(W::I64And);
            self.e(W::I64Add);
            self.push(carry_in);
            self.e(W::I64Add);
            self.e(W::LocalTee(r));
            self.e(W::I64Const(32));
            self.e(W::I64ShrU);
            self.e(W::LocalSet(c));
            self.e(W::LocalGet(r));
            self.e(W::I64Const(m as i64));
            self.e(W::I64And);
            self.e(W::LocalSet(r));
        } else {
            self.push(a);
            self.push(b);
            self.e(W::I64Add);
            self.push(carry_in);
            self.e(W::I64Add);
            self.e(W::LocalSet(r));
            // carry out: r < a, or r == a with a carry in
            self.e(W::LocalGet(r));
            self.push(a);
            self.e(W::I64LtU);
            self.e(W::LocalGet(r));
            self.push(a);
            self.e(W::I64Eq);
            self.push(carry_in);
            self.e(W::I32WrapI64);
            self.e(W::I32And);
            self.e(W::I32Or);
            self.e(W::I64ExtendI32U);
            self.e(W::LocalSet(c));
        }
        // overflow: the operands have the same sign and the result another
        let sign = w.bits() as i64 - 1;
        self.push(a);
        self.e(W::LocalGet(r));
        self.e(W::I64Xor);
        self.push(b);
        self.e(W::LocalGet(r));
        self.e(W::I64Xor);
        self.e(W::I64And);
        self.e(W::I64Const(sign));
        self.e(W::I64ShrU);
        self.e(W::I64Const(1));
        self.e(W::I64And);
        self.e(W::LocalSet(v));
        // NZCV
        self.e(W::LocalGet(r));
        self.e(W::I64Const(sign));
        self.e(W::I64ShrU);
        self.e(W::I64Const(31));
        self.e(W::I64Shl);
        self.e(W::LocalGet(r));
        self.e(W::I64Eqz);
        self.e(W::I64ExtendI32U);
        self.e(W::I64Const(30));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        self.e(W::LocalGet(c));
        self.e(W::I64Const(29));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        self.e(W::LocalGet(v));
        self.e(W::I64Const(28));
        self.e(W::I64Shl);
        self.e(W::I64Or);
        let f = self.set64();
        self.set_record(fk::NZCV, TV::C(0), TV::C(0), f);
        TV::L(r)
    }
    fn logic_flags(&mut self, w: Width, r: TV) {
        self.set_record(logic_kind(w), TV::C(0), TV::C(0), r);
    }

    fn load(&mut self, addr: TV, size: u32, p: Priv, aligned: bool) -> TV {
        if aligned {
            self.alignment(addr, size);
        }
        let table = self.table_of(p);
        let v = self.t64();
        let e = self.tlb_hit(addr, size, table, false);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.e(match size {
            1 => W::I64Load8U(ma(0, 0)),
            2 => W::I64Load16U(ma(0, 0)),
            4 => W::I64Load32U(ma(0, 0)),
            _ => W::I64Load(ma(0, 0)),
        });
        self.e(W::LocalSet(v));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(Self::flags_of(size, p)));
        self.e(W::Call(F_LOAD));
        self.e(W::LocalSet(v));
        self.after_rt();
        self.close();
        TV::L(v)
    }
    fn store(&mut self, addr: TV, size: u32, v: TV, p: Priv, aligned: bool) {
        if aligned {
            self.alignment(addr, size);
        }
        self.has_store = true;
        let table = self.table_of(p);
        let e = self.tlb_hit(addr, size, table, true);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.push(v);
        self.e(match size {
            1 => W::I64Store8(ma(0, 0)),
            2 => W::I64Store16(ma(0, 0)),
            4 => W::I64Store32(ma(0, 0)),
            _ => W::I64Store(ma(0, 0)),
        });
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(Self::flags_of(size, p)));
        self.push(v);
        self.e(W::Call(F_STORE));
        self.after_rt();
        self.close();
    }
    fn load_exclusive(&mut self, addr: TV, size: u32, pair: bool) -> (TV, TV) {
        self.push(addr);
        self.e(W::I32Const((size | if pair { 0x100 } else { 0 }) as i32));
        self.e(W::Call(F_LDX));
        let lo = self.set64();
        self.after_rt();
        if pair {
            self.ctx_load64(ctx::SCRATCH);
            let hi = self.set64();
            (lo, hi)
        } else {
            (lo, TV::C(0))
        }
    }
    fn store_exclusive(&mut self, addr: TV, size: u32, pair: bool, lo: TV, hi: TV) -> TV {
        self.has_store = true;
        self.push(addr);
        self.e(W::I32Const((size | if pair { 0x100 } else { 0 }) as i32));
        self.push(lo);
        self.push(hi);
        self.e(W::Call(F_STX));
        self.e(W::I64ExtendI32U);
        let r = self.set64();
        self.after_rt();
        r
    }
    fn clear_exclusive(&mut self) {
        self.e(W::Call(F_CLREX));
    }
    fn barrier(&mut self, b: Barrier) {
        if b == Barrier::Full {
            self.e(W::AtomicFence);
        }
    }
}

struct Body<'u, 'a> {
    em: Emitter<'a>,
    unit: &'u Unit,
    /// the code runs at EL0
    el0: bool,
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

impl<'u, 'a> Body<'u, 'a> {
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
            (self.em.valid, self.em.dirty) = self.ins[x];
            // what is known of the flags record holds only if the block before is the only way here
            if !std::mem::take(&mut carry_known) {
                self.em.known = None;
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
                        self.to_entry(k);
                    }
                    // a branch out of the function: a tail call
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
        self.em.need(valid);
        self.em.store_bits(self.em.dirty & !dirty);
    }

    /// Continue at entry `k` of this unit: back to the head.
    fn to_entry(&mut self, k: u32) {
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
    }

    /// The head: branch to the entry asked for.
    fn head(&mut self) {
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
    }

    /// Call the unit in the table slot on the stack (an i32), for the guest call to `target` that returns to `next`.
    fn call_slot(&mut self, target: TV, next: u64) {
        let slot = self.em.t32();
        self.em.e(W::LocalSet(slot));
        self.em.sync();
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(ctx::PC, 3)));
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
        self.em.ctx_load64(ctx::PC);
        self.em.push(TV::A(next));
        self.em.e(W::I64Ne);
        self.em.e(W::I32Or);
        self.em.open_if(false);
        // (if the callee did not start, the dispatcher is at the target of a call)
        self.em.ctx_addr();
        self.em.ctx_load64(ctx::PC);
        self.em.push(target);
        self.em.e(W::I64Eq);
        self.em.e(W::I32Store(ma(ctx::CALLT, 2)));
        self.em.ctx_load64(ctx::PC);
        let r = self.em.set64();
        self.em.exit(r, EXITED, why::CALLEE_LEFT);
        self.em.close();
    }

    /// The guest branches to another function: this activation ends and that function's begins (a wasm tail call).
    fn tail_call(&mut self, target: u64, slot: u32, orig: u64) {
        self.callee_delta(target, orig);
        self.em.e(W::I32Const((self.tbase + slot) as i32));
        self.tail_call_slot(TV::A(target));
    }

    /// Tell the unit about to be called where its code is now.
    fn callee_delta(&mut self, target: u64, orig: u64) {
        self.em.ctx_addr();
        self.em.e(W::LocalGet(L_DELTA));
        self.em.e(W::I64Const(target.wrapping_sub(orig) as i64));
        self.em.e(W::I64Add);
        self.em.e(W::I64Store(ma(ctx::DELTA, 3)));
    }

    /// The tail call to the unit whose table index is on the stack.
    fn tail_call_slot(&mut self, target: TV) {
        let index = self.em.t32();
        self.em.e(W::LocalSet(index));
        self.em.store_bits(self.em.dirty);
        self.em.ctx_addr();
        self.em.push(target);
        self.em.e(W::I64Store(ma(ctx::PC, 3)));
        self.em.ctx_addr();
        self.em.e(W::I32Const(0));
        self.em.e(W::I32Store(ma(ctx::ENTRY, 2)));
        // (2: the target of a branch out of a function, which may or may not be the entry of one)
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

    /// Leaves in `L_E` the table index of the unit for the function at `v`, or a negative number if there is none
    /// now: from the table of call targets, or from the runtime (which fills the table).
    fn unit_index(&mut self, v: TV) {
        let k = self.em.t32();
        self.em.push(v);
        self.em.e(W::I32WrapI64);
        self.em.e(W::I32Const(2));
        self.em.e(W::I32ShrU);
        self.em.e(W::I32Const(CALLS as i32 - 1));
        self.em.e(W::I32And);
        self.em.e(W::I32Const(5));
        self.em.e(W::I32Shl);
        self.em.e(W::LocalGet(L_CTX));
        self.em.e(W::I32Add);
        self.em.e(W::LocalTee(k));
        self.em.e(W::I64Load(ma(self.calls, 3)));
        self.em.push(v);
        self.em.e(W::I64Eq);
        self.em.open_if(true);
        self.em.e(W::LocalGet(k));
        self.em.e(W::I32Load(ma(self.calls + 8, 2)));
        self.em.e(W::I32Const(1));
        self.em.e(W::I32Sub);
        self.em.e(W::LocalSet(L_E));
        self.em.ctx_addr();
        self.em.e(W::LocalGet(k));
        self.em.e(W::I64Load(ma(self.calls + 16, 3)));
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
    }

    /// Leave for the dispatcher at the target of a call (1) or of a branch out of the function (2).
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
        // The exits of the block, chained by the set of written locals (as x86's): one store per written register.
        let mut masks: Vec<u64> = Vec::new();
        let mut d = self.ins[x].1;
        for (here, i) in self.unit.blocks[x].at() {
            if masks.last().is_none_or(|l| *l != d) {
                masks.push(d);
            }
            let info = probe(i, here, self.el0);
            if info.terminal() || info.syncs || matches!(info.kind, Kind::Call(_) | Kind::CallInd) {
                break;
            }
            d |= info.defs;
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
        self.em.e(W::LocalGet(L_WHY));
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
        (self.em.valid, self.em.dirty) = self.ins[x];
        let mut block_stored = false;
        let n_insns = blk.insns.len();
        for (n, (here, i)) in blk.at().enumerate() {
            let last = n + 1 == n_insns;
            let next = here.wrapping_add(4);
            if probe(i, here, self.el0).terminal() {
                self.interp_exit(here);
                return None;
            }
            let frames = self.em.frames.len();
            let mark = self.em.code.len();
            let before = (self.em.valid, self.em.dirty, self.em.known);
            self.em.n64 = 0;
            self.em.n32 = 0;
            self.em.unsupported = false;
            self.em.has_store = false;
            self.em.cur_ip = here;
            self.em.cur_insn = i;
            self.em.not = None;
            let flow = match sys_op(i, self.el0) {
                Some(op) => {
                    self.em.sys(op);
                    Flow::Next
                }
                None if crate::step::is_fp_simd(i) => {
                    self.em.fp(i);
                    Flow::Next
                }
                None => crate::sem::exec(&mut self.em, i, here),
            };
            if self.em.unsupported || matches!(flow, Flow::Other | Flow::Undefined) {
                // take the instruction's code back: the reference runs it
                self.em.code.truncate(mark);
                self.em.frames.truncate(frames);
                self.em.hints.retain(|h| (h.0 as usize) < mark);
                (self.em.valid, self.em.dirty, self.em.known) = before;
                self.interp_exit(here);
                return None;
            }
            // Code that was written is looked at where control is transferred: once, at the end of a block that
            // stored.
            block_stored |= self.em.has_store;
            let leave_to = |b: &mut Self, pc: TV| {
                if block_stored && last {
                    b.em.e(W::LocalGet(L_LEAVE));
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
                },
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
                Flow::Jump(v) => {
                    leave_to(self, v);
                    self.em.sync();
                    self.em.attention_check(here);
                    if let Some(table) = self.table {
                        self.jump_into(v, table);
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
                    // a place in this function that is not an entry yet (the dispatcher learns it), or code with
                    // no unit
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
                Flow::Other | Flow::Undefined => unreachable!(),
            }
        }
        unreachable!("a block has at least one instruction")
    }

    /// An indirect branch to an entry of this function goes through the head (the table of entries by address).
    fn jump_into(&mut self, v: TV, table: EntryTable) {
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
/// some way into it has dirty (and all have valid). A wrong prediction costs time, not correctness
/// (`Body::reconcile`).
fn entry_states(
    unit: &Unit,
    el0: bool,
    succ: &[Vec<usize>],
    shape: &Shape,
    root: usize,
) -> Vec<(u64, u64)> {
    let n = succ.len();
    // what each instruction of a block touches and writes, and whether it is a call
    let effect: Vec<Vec<(u64, u64, bool)>> = (0..root)
        .map(|b| {
            unit.blocks[b]
                .at()
                .map(|(a, i)| probe(i, a, el0))
                .take_while(|info| !info.terminal())
                .map(|info| {
                    (
                        info.uses | info.defs,
                        info.defs,
                        info.syncs || matches!(info.kind, Kind::Call(_) | Kind::CallInd),
                    )
                })
                .collect()
        })
        .collect();
    let out = |b: usize, (mut v, mut d): (u64, u64)| -> (u64, u64) {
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
    let mut ins = vec![(ALL, 0u64); n];
    ins[root] = (0, 0);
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
pub fn settle_entries(unit: &mut Unit, el0: bool) {
    let root = unit.blocks.len();
    loop {
        let mut succ: Vec<Vec<usize>> = (0..root).map(|b| successors(unit, b, el0)).collect();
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

/// The module of a unit: one function `f: () -> i32` (the status). `el0`: the unit runs at EL0. `table`: its table
/// of entries by address, if it has indirect jumps. `slot_for(t)`: the slot of the unit of a direct callee or
/// branch target outside the function, and the address its code was translated at.
#[allow(clippy::too_many_arguments)]
pub fn emit(
    unit: &mut Unit,
    el0: bool,
    slot: u32,
    tbase: u32,
    table: Option<EntryTable>,
    shared_memory: bool,
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
) -> Vec<u8> {
    // the flow graph, with the head as one more node that leads to every entry; an edge that structured control
    // flow cannot express is taken through the head, so its target becomes an entry
    let root = unit.blocks.len();
    let (succ, shp) = loop {
        let mut succ: Vec<Vec<usize>> = (0..root).map(|b| successors(unit, b, el0)).collect();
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
    let ins = entry_states(unit, el0, &succ, &shp, root);
    let em = Emitter {
        code: Vec::new(),
        hints: Vec::new(),
        tlb: TLB_OFF + el0 as u64 * TLB_BYTES,
        tlb_el0: TLB_OFF + TLB_BYTES,
        known: None,
        valid: 0,
        dirty: 0,
        frames: Vec::new(),
        n64: 0,
        n32: 0,
        unsupported: false,
        cur_ip: 0,
        cur_insn: 0,
        has_store: false,
        not: None,
        slot_for,
    };
    let mut b = Body {
        em,
        unit,
        el0,
        succ: &succ,
        shape: &shp,
        root,
        slot,
        tbase,
        table,
        calls: CALLS_OFF + el0 as u64 * CALLS_BYTES,
        ins: &ins,
    };
    let head_locals = HeadLocals {
        ctx: L_CTX,
        entry: L_ENTRY,
        delta: L_DELTA,
        pc: L_PC,
        status: L_STATUS,
    };
    tm_engine::wasm::head(&mut b.em, head_locals, slot, ctx::PC);
    b.em.open(W::Block(BlockType::Empty), Frame::Exit);
    b.tree(root);
    b.em.e(W::Unreachable);
    b.em.close();
    tm_engine::wasm::tail(&mut b.em, head_locals, ctx::PC);
    let code = tm_engine::wasm::Code {
        code: std::mem::take(&mut b.em.code),
        hints: b.em.hints.iter().map(|&(at, v)| (at, v as u32)).collect(),
    };
    tm_engine::wasm::unit_module(&tm_engine::wasm::UnitModule {
        imports: &RT_IMPORTS,
        locals: &LOCALS,
        code: &code,
        shared_memory,
        name: &format!("g{:x}", unit.entry),
    })
}
