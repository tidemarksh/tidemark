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
use super::rt::{TLB_BYTES, TLB_OFF, ctx, fk, why};
use super::unit::{A64, Unit};
use crate::mem::Priv;
use crate::ops::{Barrier, Bin, Cmp, Flow, Ops, Un, W as Width};
use tm_engine::flow::{Effect, Frame, Locals, Lowering, Placement, TB, TV};
use tm_engine::host::EXITED;
use tm_engine::wasm::{Sink, ma};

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
    /// the instructions as the unit search sees them (at the unit's level)
    set: A64,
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

impl Lowering for Emitter<'_> {
    type Insns = A64;
    type Known = Option<u32>;
    const LOCALS: Locals = Locals {
        ctx: L_CTX,
        entry: L_ENTRY,
        delta: L_DELTA,
        pc: L_PC,
        status: L_STATUS,
        leave: L_LEAVE,
        e: L_E,
        why: L_WHY,
    };
    const PC: u64 = ctx::PC;
    const F_SLOT: u32 = F_SLOT;
    const ALL: u64 = ALL;

    fn insns(&self) -> &A64 {
        &self.set
    }
    fn terminal(&self, at: u64, i: &u32) -> bool {
        probe(*i, at, self.set.el0).terminal()
    }
    fn effect(&self, at: u64, i: &u32) -> Effect {
        let info = probe(*i, at, self.set.el0);
        Effect {
            touched: info.uses | info.defs,
            defs: info.defs,
            resets: info.syncs || matches!(info.kind, Kind::Call(_) | Kind::CallInd),
        }
    }
    fn lower(&mut self, here: u64, i: u32) -> Option<tm_engine::flow::Flow> {
        use tm_engine::flow::Flow as F;
        let (frames, mark) = (self.frames.len(), self.code.len());
        let before = (self.valid, self.dirty, self.known);
        self.n64 = 0;
        self.n32 = 0;
        self.unsupported = false;
        self.has_store = false;
        self.cur_ip = here;
        self.cur_insn = i;
        self.not = None;
        let flow = match sys_op(i, self.set.el0) {
            Some(op) => {
                self.sys(op);
                Flow::Next
            }
            None if crate::step::is_fp_simd(i) => {
                self.fp(i);
                Flow::Next
            }
            None => crate::sem::exec(self, i, here),
        };
        if self.unsupported || matches!(flow, Flow::Other | Flow::Undefined) {
            // take the instruction's code back: the reference runs it
            self.code.truncate(mark);
            self.frames.truncate(frames);
            self.hints.retain(|h| (h.0 as usize) < mark);
            (self.valid, self.dirty, self.known) = before;
            return None;
        }
        Some(match flow {
            Flow::Next => F::Next,
            Flow::Branch(t) => F::Branch(t),
            Flow::CondBranch(c, t) => F::CondBranch(c, t),
            Flow::Call(t) => F::Call(t),
            Flow::CallInd(v) => F::CallInd(v),
            Flow::Jump(v) => F::Jump(v),
            Flow::Ret(v) => F::Ret(v),
            Flow::Other | Flow::Undefined => unreachable!(),
        })
    }
    fn has_store(&self) -> bool {
        self.has_store
    }
    fn valid(&self) -> u64 {
        self.valid
    }
    fn set_valid(&mut self, v: u64) {
        self.valid = v;
    }
    fn dirty(&self) -> u64 {
        self.dirty
    }
    fn set_dirty(&mut self, d: u64) {
        self.dirty = d;
    }
    fn known(&self) -> Option<u32> {
        self.known
    }
    fn set_known(&mut self, k: Option<u32>) {
        self.known = k;
    }
    fn forget_known(&mut self) {
        self.known = None;
    }
    fn load(&mut self, bits: u64) {
        self.need(bits);
    }
    fn store_bits(&mut self, bits: u64) {
        Emitter::store_bits(self, bits);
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
pub fn settle_entries(unit: &mut Unit, el0: bool) {
    tm_engine::flow::settle_entries(&A64 { el0 }, unit);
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
        set: A64 { el0 },
    };
    let placement = Placement {
        slot,
        tbase,
        table,
        user: el0,
    };
    let mut em = tm_engine::flow::assemble(em, unit, placement);
    let code = tm_engine::wasm::Code {
        code: std::mem::take(&mut em.code),
        hints: em.hints.iter().map(|&(at, v)| (at, v as u32)).collect(),
    };
    tm_engine::wasm::unit_module(&tm_engine::wasm::UnitModule {
        imports: &RT_IMPORTS,
        locals: &LOCALS,
        code: &code,
        shared_memory,
        name: &format!("g{:x}", unit.entry),
    })
}
