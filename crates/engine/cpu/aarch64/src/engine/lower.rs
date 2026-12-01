//! One AArch64 instruction as wasm, for a unit's function ([`tm_engine::flow`] assembles the rest).
//!
//! X0..X30, the stack pointer in use and the record of the last flag-setting operation live in wasm locals for the
//! whole activation of the unit; they are written to the context block only where someone else must see them: at
//! a call to another unit and when the unit leaves. The meaning of each instruction is `crate::sem`, run on this
//! emitter as its `Ops` backend: what it computes becomes wasm. Control flow inside the unit is structured wasm
//! control flow ([`tm_engine::shape`]).
//!
//! The flags are not computed where they are set: the record (`rt::fk`: an addition, a subtraction or a logical
//! result, with its operands) is, and a condition right after a comparison is a wasm comparison of its operands.

use wasm_encoder::{BlockType, Instruction as W, ValType};

use super::rt::{TLB_BYTES, TLB_OFF, ctx, fk, why};
use super::{A64, Unit};
use crate::mem::Priv;
use crate::ops::{Barrier, Bin, Cmp, Flow, Ops, Un, W as Width};
use crate::probe::{ALL, FLAGS, Kind, SP, SysOp, SysSrc, probe, sys_op};
use tm_engine::emit::{Base, Places};
use tm_engine::flow::{Effect, Locals, Lowered, Lowering, Placement, TB, TV};
use tm_engine::host::EXITED;
use tm_engine::wasm::{Sink, ga, ma};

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
// locals: v128
const TX: u32 = T32 + N32;
const NX: u32 = 8;
// locals: f64 (the floating-point arithmetic translated code computes, `fpa`)
const TF: u32 = TX + NX;
const NF: u32 = 8;
/// the stack plan's: the stack window's page difference to the guest's memory (i64), and whether it was found (i32)
const L_SDELTA: u32 = TF + NF;
const L_SOK: u32 = L_SDELTA + 1;
const LOCALS: [(u32, ValType); 6] = [
    (T64 + N64, ValType::I64),
    (7 + N32, ValType::I32),
    (NX, ValType::V128),
    (NF, ValType::F64),
    (1, ValType::I64),
    (1, ValType::I32),
];

// imported functions (after them comes the unit's own function)
pub(super) const F_LOAD: u32 = 0;
pub(super) const F_STORE: u32 = 1;
const F_FLAGS: u32 = 2;
const F_SLOT: u32 = 3;
const F_LDX: u32 = 4;
const F_STX: u32 = 5;
const F_CLREX: u32 = 6;
const F_DCZVA: u32 = 7;
const F_MRS: u32 = 8;
const F_DAIF: u32 = 9;
const F_FP: u32 = 10;
const F_MSR: u32 = 11;
const F_LOAD128: u32 = 12;
const F_STORE128: u32 = 13;

/// Names, parameters and results of the runtime functions a unit imports (module "rt"), in order (`rt.rs`'s
/// `rta_*`, exported by the engine's module as `rt_*`).
pub const RT_IMPORTS: [(&str, &[ValType], &[ValType]); 14] = {
    use ValType::{I32, I64};
    [
        ("load", &[I64, I32], &[I64]),
        ("store", &[I64, I32, I64], &[]),
        ("flags", &[I32, I64, I64, I64], &[I64]),
        ("slot", &[I64], &[I32]),
        ("ldx", &[I64, I32], &[I64]),
        ("stx", &[I64, I32, I64, I64], &[I32]),
        ("clrex", &[], &[]),
        ("dczva", &[I64], &[]),
        ("mrs", &[I32], &[I64]),
        ("daif", &[I32, I64], &[]),
        ("fp", &[I32, I64], &[]),
        ("msr", &[I32, I64], &[]),
        ("load128", &[I64, I32], &[]),
        ("store128", &[I64, I32], &[]),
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
    /// the code, the blocks, the temporaries, and the primitives every instruction set's emitter shares
    base: Base,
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
    /// the instruction being translated
    cur_insn: u32,
    /// the value last made as the complement of another of this width (SUBS is `a + !b + 1`): (complement, of)
    not: Option<(TV, TV, Width)>,
    slot_for: &'a mut dyn FnMut(u64) -> Option<(u32, u64)>,
    /// where the module's region of the table starts (the glue functions are at `GLUE_BASE` and after, from it)
    tbase: u32,
    /// the instructions as the unit search sees them (at the unit's level)
    set: A64,
    /// The unit's stack plan (`tm_engine::stack`): per instruction address, SP minus the function's SP at its entry;
    /// the offsets the activation's one check covers; how far below and above SP at an entry the window lies
    sp_plan: Option<std::collections::HashMap<u64, i64>>,
    sp_lo: i64,
    sp_hi: i64,
    sp_window: Option<(i64, i64)>,
    /// SP's offset where code is being emitted, and the temporaries that are SP at the entry plus a known offset
    sp_cur: Option<i64>,
    sp_prov: Vec<(u32, i64)>,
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
        self.base.at()
    }
    fn hint(&mut self, likely: u32) {
        self.base.hint(likely);
    }
}

impl<'a> Emitter<'a> {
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
    /// pop a value of the width (an i32 is zero-extended) into a fresh i64 temporary
    fn set_w(&mut self, w: Width) -> TV {
        if w == Width::W32 {
            self.e(W::I64ExtendI32U);
        }
        self.set64()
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
    /// The inline check of a load or a store missed, and the runtime function's own arguments are on the stack: pass
    /// along what is not yet in the context block (the registers and SP by a mask, the flags record) and where the
    /// instruction is, and call the glue function for that many values (`super::glue`): it throws if the access
    /// raises an exception or writes translated code, so nothing here checks after it. False: more registers are
    /// unwritten than the glue takes (nothing was emitted).
    fn glue_call(&mut self, store: bool) -> bool {
        use super::glue::{FIRST_GLUE_TYPE, glue_kind};
        use tm_engine::layout::{GLUE_BASE, GLUE_REGS};
        let d = self.dirty;
        let regs = (d & 0xffff_ffff) as u32;
        let flags = d & FLAGS != 0;
        let n = regs.count_ones();
        if d & !(0xffff_ffff | FLAGS) != 0 || n > GLUE_REGS {
            return false;
        }
        self.e(W::I32Const(regs as i32));
        let at = self.cur_ip;
        self.push(TV::A(at));
        if flags {
            for l in [L_FK, L_FA, L_FB, L_FR] {
                self.e(W::LocalGet(l));
            }
        }
        for r in 0..32 {
            if regs & (1 << r) != 0 {
                // (SP's local follows X30's, as its word in the context block does)
                self.e(W::LocalGet(L_X + r));
            }
        }
        let kind = glue_kind(store, flags, n);
        self.e(W::I32Const(
            (self.tbase as u64 + GLUE_BASE + 1 + kind as u64) as i32,
        ));
        self.base.call_glue(FIRST_GLUE_TYPE, kind);
        true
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
        let at = self.cur_ip;
        self.push(TV::A(at));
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
                // At EL1 (Linux's clear_page: 64 of these a page; about 480,000 runtime calls a second in a parallel
                // build on two processors), the block's 64 bytes as four 16-byte stores where the inline table lets
                // its page be written; else, and at EL0 (where SCTLR_EL1.DZE decides), the runtime
                let kernel = self.tlb == TLB_OFF;
                if kernel {
                    let block =
                        self.bin(Bin::And, Width::W64, v, TV::C(!(crate::sys::ZVA_BYTES - 1)));
                    let table = self.tlb;
                    let e = self.tlb_hit(block, crate::sys::ZVA_BYTES as u32, table, true);
                    self.open_if(true);
                    for k in 0..crate::sys::ZVA_BYTES / 16 {
                        self.tlb_address(block, e, table);
                        self.e(W::V128Const(0));
                        self.e(W::V128Store(ga(16 * k, 0)));
                    }
                    self.e(W::Else);
                }
                self.push(v);
                self.e(W::Call(F_DCZVA));
                self.after_rt();
                if kernel {
                    self.close();
                }
            }
        }
    }
    /// SP plus a known offset (from SP at the function's entry), if `v` is such a value.
    fn sp_of(&self, v: TV) -> Option<i64> {
        match v {
            TV::L(L_SP) => self.sp_cur,
            TV::L(l) => self.sp_prov.iter().rev().find(|p| p.0 == l).map(|p| p.1),
            _ => None,
        }
    }
    /// Whether the access is inside what the activation's one stack check covers: then it is made without a look-up,
    /// at the address plus `L_SDELTA` when `L_SOK` is 1.
    fn direct(&self, addr: TV, size: u32) -> bool {
        self.sp_of(addr)
            .is_some_and(|o| o >= self.sp_lo && o + size as i64 <= self.sp_hi)
    }
    fn direct_address(&mut self, addr: TV) {
        self.push(addr);
        self.e(W::LocalGet(L_SDELTA));
        self.e(W::I64Add);
        // (a 32-bit guest memory takes an i32 address)
        if !self.guest64 {
            self.e(W::I32WrapI64);
        }
    }
    /// Translated code may run a floating-point or SIMD instruction itself only where CPACR_EL1.FPEN lets it;
    /// elsewhere the reference runs it (and raises the trap).
    fn fp_check(&mut self) {
        self.ctx_load32(ctx::FPEN);
        if self.set.el0 {
            self.e(W::I32Const(3));
            self.e(W::I32Ne);
        } else {
            self.e(W::I32Const(1));
            self.e(W::I32And);
            self.e(W::I32Eqz);
        }
        self.open_if(false);
        self.bail();
        self.close();
    }
    /// What pushes the start of the vCPU's block (as `ctx_addr` does), for code made apart.
    fn ctx_w(&self) -> W<'static> {
        if self.konst {
            W::I32Const(self.cbase as i32)
        } else {
            W::LocalGet(L_CTX)
        }
    }
    /// General register `r` as an operand of a SIMD instruction (31: zero).
    fn xz(&mut self, r: u32) -> TV {
        if r == 31 { TV::C(0) } else { Ops::x(self, r) }
    }
    fn set_xz(&mut self, r: u32, v: TV) {
        if r != 31 {
            Ops::set_x(self, r, v);
        }
    }
    /// The low 64 bits of SIMD register `r`, into a fresh temporary (the high 64 bits: `high`).
    fn v_word(&mut self, r: u32, high: bool) -> TV {
        self.ctx_load64(ctx::v(r) + 8 * high as u64);
        self.set64()
    }
    /// SIMD register `r` becomes the 64-bit value `v`, zero-extended.
    fn set_v_word(&mut self, r: u32, v: TV) {
        self.ctx_addr();
        self.push(v);
        self.e(W::I64Store(ma(ctx::v(r), 3)));
        self.ctx_addr();
        self.e(W::I64Const(0));
        self.e(W::I64Store(ma(ctx::v(r) + 8, 3)));
    }
    /// A 16-byte load from `addr`, into a fresh v128 temporary.
    fn load128(&mut self, addr: TV) -> u32 {
        let t = self.tx();
        let table = self.tlb;
        let e = self.tlb_hit(addr, 16, table, false);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.e(W::V128Load(ga(0, 0)));
        self.e(W::LocalSet(t));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(16));
        self.e(W::Call(F_LOAD128));
        self.after_rt();
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::SCRATCH, 0)));
        self.e(W::LocalSet(t));
        self.close();
        t
    }
    /// A 16-byte store of SIMD register `r` to `addr`.
    fn store128(&mut self, addr: TV, r: u32) {
        self.has_store = true;
        let table = self.tlb;
        let e = self.tlb_hit(addr, 16, table, true);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::v(r), 0)));
        self.e(W::V128Store(ga(0, 0)));
        self.e(W::Else);
        self.ctx_addr();
        self.ctx_addr();
        self.e(W::V128Load(ma(ctx::v(r), 0)));
        self.e(W::V128Store(ma(ctx::SCRATCH, 0)));
        self.push(addr);
        self.e(W::I32Const(16));
        self.e(W::Call(F_STORE128));
        self.after_rt();
        self.close();
    }
    /// `a + off`, as a value.
    fn plus(&mut self, a: TV, off: i64) -> TV {
        match a {
            TV::C(c) => TV::C(c.wrapping_add(off as u64)),
            TV::A(c) => TV::A(c.wrapping_add(off as u64)),
            _ if off == 0 => a,
            _ => {
                self.push(a);
                self.e(W::I64Const(off));
                self.e(W::I64Add);
                self.set64()
            }
        }
    }
    /// A load or store of SIMD and floating-point registers (not of structures) translated code makes itself, as
    /// `fp::load_store`. False: not one of these (nothing was emitted).
    fn vmem(&mut self, i: u32) -> bool {
        let Some(m) = VMem::of(i) else { return false };
        self.fp_check();
        let base = |em: &mut Self, rn: u32| {
            if rn == 31 {
                em.sp_base()
            } else {
                Ops::x(em, rn)
            }
        };
        let (addr, wb) = match m.addr {
            Addr::Literal(off) => (TV::A(self.cur_ip.wrapping_add(off as u64)), None),
            Addr::Imm { rn, off, post, wb } => {
                let b = base(self, rn);
                let a = self.plus(b, off);
                (if post { b } else { a }, wb.then_some((rn, a)))
            }
            Addr::Reg { rn, rm, ext, shift } => {
                let b = base(self, rn);
                let x = self.xz(rm);
                self.push(x);
                match ext {
                    Ext::Uxtw => {
                        self.e(W::I64Const(0xffff_ffff));
                        self.e(W::I64And);
                    }
                    Ext::Sxtw => {
                        self.e(W::I32WrapI64);
                        self.e(W::I64ExtendI32S);
                    }
                    Ext::X => {}
                }
                if shift > 0 {
                    self.e(W::I64Const(shift as i64));
                    self.e(W::I64Shl);
                }
                self.push(b);
                self.e(W::I64Add);
                (self.set64(), None)
            }
        };
        let regs: Vec<u32> = std::iter::once(m.rt).chain(m.rt2).collect();
        let mut addrs = vec![addr];
        if m.rt2.is_some() {
            let a2 = self.plus(addr, m.size as i64);
            addrs.push(a2);
        }
        if m.load {
            // (every access first, then the registers: a fault leaves them as they were)
            if m.size == 16 {
                let ts: Vec<u32> = addrs.iter().map(|&a| self.load128(a)).collect();
                for (&r, t) in regs.iter().zip(ts) {
                    self.ctx_addr();
                    self.e(W::LocalGet(t));
                    self.e(W::V128Store(ma(ctx::v(r), 0)));
                }
            } else {
                let vs: Vec<TV> = addrs
                    .iter()
                    .map(|&a| Ops::load(self, a, m.size, Priv::Current, false))
                    .collect();
                for (&r, v) in regs.iter().zip(vs) {
                    self.set_v_word(r, v);
                }
            }
        } else {
            for (&r, &a) in regs.iter().zip(&addrs) {
                if m.size == 16 {
                    self.store128(a, r);
                } else {
                    let v = self.v_word(r, false);
                    Ops::store(self, a, m.size, v, Priv::Current, false);
                }
            }
        }
        if let Some((rn, a)) = wb {
            if rn == 31 {
                Ops::set_sp(self, a);
            } else {
                Ops::set_x(self, rn, a);
            }
        }
        true
    }
    /// Advanced SIMD data processing translated code computes itself (`vec::data`). False: nothing was emitted.
    fn vdata(&mut self, i: u32) -> bool {
        let ctx_w = self.ctx_w();
        let tmp = TX + NX - 1;
        let Some((code, rd)) = super::vec::data(
            i,
            &mut |out, r| {
                out.push(ctx_w.clone());
                out.push(W::V128Load(ma(ctx::v(r), 0)));
            },
            tmp,
        ) else {
            return false;
        };
        self.fp_check();
        self.ctx_addr();
        for w in code {
            self.e(w);
        }
        self.e(W::V128Store(ma(ctx::v(rd), 0)));
        true
    }
    /// The moves between general and SIMD registers translated code makes itself: DUP (general), INS (general),
    /// UMOV, SMOV, FMOV (general), FMOV (register). False: nothing was emitted.
    fn vmove(&mut self, i: u32) -> bool {
        use crate::fp::{bit, bits};
        let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        // copy with a general register: 0 Q op 01110000 imm5 0 imm4 1 Rn Rd
        if i & 0x9fe0_8400 == 0x0e00_0400 && bit(i, 29) == 0 {
            let q = bit(i, 30) != 0;
            let imm5 = bits(i, 20, 16);
            let imm4 = bits(i, 14, 11);
            if imm5 & 0xf == 0 {
                return false;
            }
            let size = imm5.trailing_zeros();
            let esize = 8u32 << size;
            let idx = (imm5 >> (size + 1)) as u8;
            match imm4 {
                // DUP (general)
                0b0001 => {
                    if esize == 64 && !q {
                        return false;
                    }
                    self.fp_check();
                    let x = self.xz(rn);
                    self.ctx_addr();
                    self.push(x);
                    if esize < 64 {
                        self.e(W::I32WrapI64);
                    }
                    self.e(match esize {
                        8 => W::I8x16Splat,
                        16 => W::I16x8Splat,
                        32 => W::I32x4Splat,
                        _ => W::I64x2Splat,
                    });
                    if !q {
                        self.e(W::V128Const(u64::MAX as i128));
                        self.e(W::V128And);
                    }
                    self.e(W::V128Store(ma(ctx::v(rd), 0)));
                }
                // INS (general)
                0b0011 => {
                    if !q {
                        return false;
                    }
                    self.fp_check();
                    let x = self.xz(rn);
                    self.ctx_addr();
                    self.ctx_addr();
                    self.e(W::V128Load(ma(ctx::v(rd), 0)));
                    self.push(x);
                    if esize < 64 {
                        self.e(W::I32WrapI64);
                    }
                    self.e(match esize {
                        8 => W::I8x16ReplaceLane(idx),
                        16 => W::I16x8ReplaceLane(idx),
                        32 => W::I32x4ReplaceLane(idx),
                        _ => W::I64x2ReplaceLane(idx),
                    });
                    self.e(W::V128Store(ma(ctx::v(rd), 0)));
                }
                // SMOV, UMOV
                0b0101 | 0b0111 => {
                    let signed = imm4 == 0b0101;
                    let ok = if signed {
                        (q && esize <= 32) || (!q && esize <= 16)
                    } else {
                        (q && esize == 64) || (!q && esize <= 32)
                    };
                    if !ok {
                        return false;
                    }
                    self.fp_check();
                    self.ctx_addr();
                    self.e(W::V128Load(ma(ctx::v(rn), 0)));
                    match (esize, signed) {
                        (8, false) => self.e(W::I8x16ExtractLaneU(idx)),
                        (8, true) => self.e(W::I8x16ExtractLaneS(idx)),
                        (16, false) => self.e(W::I16x8ExtractLaneU(idx)),
                        (16, true) => self.e(W::I16x8ExtractLaneS(idx)),
                        (32, _) => self.e(W::I32x4ExtractLane(idx)),
                        _ => self.e(W::I64x2ExtractLane(idx)),
                    }
                    if esize < 64 {
                        self.e(if signed {
                            W::I64ExtendI32S
                        } else {
                            W::I64ExtendI32U
                        });
                    }
                    if signed && !q {
                        // (a W register: the high half zero)
                        self.e(W::I64Const(0xffff_ffff));
                        self.e(W::I64And);
                    }
                    let v = self.set64();
                    self.set_xz(rd, v);
                }
                _ => return false,
            }
            return true;
        }
        // FMOV (general): sf 0 0 11110 type 1 rmode opcode 000000 Rn Rd
        if i & 0x7f20_fc00 == 0x1e20_0000 {
            let sf = bit(i, 31);
            let t = bits(i, 23, 22);
            let rmode = bits(i, 20, 19);
            let opcode = bits(i, 18, 16);
            match (sf, t, rmode, opcode) {
                // FMOV Wd, Sn / Xd, Dn; FMOV Sd, Wn / Dd, Xn
                (0, 0, 0, 0b110) | (1, 1, 0, 0b110) => {
                    self.fp_check();
                    let v = self.v_word(rn, false);
                    let v = if sf == 0 {
                        self.push(v);
                        self.e(W::I64Const(0xffff_ffff));
                        self.e(W::I64And);
                        self.set64()
                    } else {
                        v
                    };
                    self.set_xz(rd, v);
                }
                (0, 0, 0, 0b111) | (1, 1, 0, 0b111) => {
                    self.fp_check();
                    let x = self.xz(rn);
                    let x = if sf == 0 {
                        self.push(x);
                        self.e(W::I64Const(0xffff_ffff));
                        self.e(W::I64And);
                        self.set64()
                    } else {
                        x
                    };
                    self.set_v_word(rd, x);
                }
                // FMOV Xd, Vn.D[1]; FMOV Vd.D[1], Xn
                (1, 2, 1, 0b110) => {
                    self.fp_check();
                    let v = self.v_word(rn, true);
                    self.set_xz(rd, v);
                }
                (1, 2, 1, 0b111) => {
                    self.fp_check();
                    let x = self.xz(rn);
                    self.ctx_addr();
                    self.push(x);
                    self.e(W::I64Store(ma(ctx::v(rd) + 8, 3)));
                }
                _ => return false,
            }
            return true;
        }
        // FMOV (register): 0 0 0 11110 type 1 000000 10000 Rn Rd, single or double
        if i & 0xff3f_fc00 == 0x1e20_4000 && bits(i, 23, 22) < 2 {
            let mask: u128 = if bits(i, 23, 22) == 0 {
                0xffff_ffff
            } else {
                u64::MAX as u128
            };
            self.fp_check();
            self.ctx_addr();
            self.ctx_addr();
            self.e(W::V128Load(ma(ctx::v(rn), 0)));
            self.e(W::V128Const(mask as i128));
            self.e(W::V128And);
            self.e(W::V128Store(ma(ctx::v(rd), 0)));
            return true;
        }
        false
    }
    /// A floating-point or SIMD instruction translated code computes itself. False: nothing was emitted (the
    /// reference runs it).
    fn vector(&mut self, i: u32) -> bool {
        self.vmem(i)
            || self.vstruct(i)
            || self.vdata(i)
            || self.vmove(i)
            || self.fpmove(i)
            || self.fparith(i)
    }
    /// FMOV (scalar, immediate), FABS, FNEG (scalar), FCSEL: no rounding and no flags (a NaN is moved as it is).
    /// False: not one of these (nothing was emitted).
    fn fpmove(&mut self, i: u32) -> bool {
        use crate::fp::bits;
        let ty = bits(i, 23, 22);
        if ty >= 2 || i & 0xff20_0000 != 0x1e20_0000 {
            return false;
        }
        let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (prec, sign) = if ty == 1 {
            (crate::fpu::Prec::D, i64::MIN)
        } else {
            (crate::fpu::Prec::S, 0x8000_0000)
        };
        let v = if i & 0x0000_1fe0 == 0x0000_1000 {
            // FMOV (immediate)
            TV::C(crate::fp::expand_imm(prec, bits(i, 20, 13)))
        } else if i & 0x001f_fc00 == 0x0000_c000 || i & 0x001f_fc00 == 0x0001_4000 {
            // FABS, FNEG
            self.fp_check();
            let n = self.v_word(rn, false);
            self.push(n);
            if i & 0x001f_fc00 == 0x0000_c000 {
                self.e(W::I64Const(!sign));
                self.e(W::I64And);
            } else {
                self.e(W::I64Const(sign));
                self.e(W::I64Xor);
            }
            self.set64()
        } else if bits(i, 11, 10) == 0b11 {
            // FCSEL
            self.fp_check();
            let n = self.v_word(rn, false);
            let m = self.v_word(rm, false);
            let c = Ops::cond(self, bits(i, 15, 12));
            Ops::select(self, c, n, m)
        } else {
            return false;
        };
        if let TV::C(_) = v {
            self.fp_check();
        }
        let v = if ty == 0 {
            self.push(v);
            self.e(W::I64Const(0xffff_ffff));
            self.e(W::I64And);
            self.set64()
        } else {
            v
        };
        self.set_v_word(rd, v);
        true
    }
    /// Scalar floating-point arithmetic translated code computes itself (`fpa`), where FPCR rounds to nearest without
    /// flushing to zero or the default NaN and the form says its result holds; elsewhere the reference runs the
    /// instruction (called from here, as `fp` does). False: not one of these (nothing was emitted).
    fn fparith(&mut self, i: u32) -> bool {
        use super::fpa;
        use crate::fp::bits;
        enum Kind {
            /// a result into Vd (from SIMD registers)
            Vector(Vec<W<'static>>),
            /// NZCV
            Compare(Vec<W<'static>>),
            /// a result into a general register
            General(Vec<W<'static>>),
        }
        let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let ty = bits(i, 23, 22);
        let double = ty == 1;
        let scalar_fp = i & 0xff20_0000 == 0x1e20_0000 && ty < 2;
        let ok = self.t32();
        let flags = self.t32();
        let r = self.t64();
        let l = fpa::Locals {
            f: std::array::from_fn(|k| TF + k as u32),
            r,
            flags,
            ok,
            rules: fpa::RULES,
        };
        let a = self.t64();
        let b = self.t64();
        let load = |em: &mut Self, reg: u32, into: u32| {
            em.ctx_load64(ctx::v(reg));
            em.e(W::LocalSet(into));
        };
        let kind = if scalar_fp && bits(i, 11, 10) == 0b10 && bits(i, 15, 12) <= 8 {
            let op = match bits(i, 15, 12) {
                0 => fpa::Bin::Mul,
                1 => fpa::Bin::Div,
                2 => fpa::Bin::Add,
                3 => fpa::Bin::Sub,
                4 => fpa::Bin::Max,
                5 => fpa::Bin::Min,
                6 => fpa::Bin::MaxNm,
                7 => fpa::Bin::MinNm,
                _ => fpa::Bin::Nmul,
            };
            self.fp_check();
            load(self, rn, a);
            load(self, rm, b);
            Kind::Vector(fpa::binary(op, double, a, b, l))
        } else if scalar_fp
            && bits(i, 14, 10) == 0b10000
            && matches!(
                bits(i, 20, 15),
                0b11 | 0b100 | 0b101 | 0b1000..=0b1100 | 0b1110 | 0b1111
            )
        {
            if matches!(bits(i, 20, 15), 0b100 | 0b101) && (bits(i, 20, 15) == 0b101) == double {
                return false;
            }
            self.fp_check();
            load(self, rn, a);
            Kind::Vector(match bits(i, 20, 15) {
                0b11 => fpa::sqrt(double, a, l),
                0b101 => fpa::convert(true, a, l),
                0b100 => fpa::convert(false, a, l),
                0b1000 => fpa::round(double, fpa::Round::Nearest, false, a, l),
                0b1001 => fpa::round(double, fpa::Round::Up, false, a, l),
                0b1010 => fpa::round(double, fpa::Round::Down, false, a, l),
                0b1011 => fpa::round(double, fpa::Round::Zero, false, a, l),
                0b1100 => fpa::round(double, fpa::Round::Away, false, a, l),
                // FRINTX, FRINTI: FPCR's mode, which the result is taken only for when it is to nearest
                0b1110 => fpa::round(double, fpa::Round::Nearest, true, a, l),
                _ => fpa::round(double, fpa::Round::Nearest, false, a, l),
            })
        } else if i & 0xff00_0000 == 0x1f00_0000 && ty < 2 {
            // FMADD, FMSUB, FNMADD, FNMSUB
            let (o1, o0) = (bits(i, 21, 21) != 0, bits(i, 15, 15) != 0);
            let c = self.t64();
            self.fp_check();
            load(self, rn, a);
            load(self, rm, b);
            load(self, bits(i, 14, 10), c);
            Kind::Vector(fpa::mul_add(double, o1 != o0, o1, a, b, c, l))
        } else if i & 0xdfbf_fc00 == 0x5e21_d800 || i & 0xdfbf_fc00 == 0x5ea1_b800 {
            // SCVTF, UCVTF, FCVTZS, FCVTZU (scalar, the integer in a SIMD register of the same size)
            let double = bits(i, 22, 22) != 0;
            let signed = bits(i, 29, 29) == 0;
            self.fp_check();
            load(self, rn, a);
            Kind::Vector(if bits(i, 16, 12) == 0b11101 {
                fpa::from_int(double, double, signed, a, l)
            } else {
                fpa::to_int(double, double, signed, a, l)
            })
        } else if scalar_fp && bits(i, 15, 10) == 0b001000 && bits(i, 2, 0) == 0 {
            self.fp_check();
            load(self, rn, a);
            load(self, rm, b);
            Kind::Compare(fpa::compare(double, a, b, bits(i, 3, 3) != 0, l))
        } else if i & 0x7f20_fc00 == 0x1e20_0000 && ty < 2 {
            let wide = bits(i, 31, 31) != 0;
            match (bits(i, 20, 19), bits(i, 18, 16)) {
                (0b00, 0b010 | 0b011) => {
                    self.fp_check();
                    let x = self.xz(rn);
                    self.push(x);
                    self.e(W::LocalSet(a));
                    Kind::Vector(fpa::from_int(double, wide, bits(i, 16, 16) == 0, a, l))
                }
                (0b11, 0b000 | 0b001) => {
                    self.fp_check();
                    load(self, rn, a);
                    Kind::General(fpa::to_int(double, wide, bits(i, 16, 16) == 0, a, l))
                }
                _ => return false,
            }
        } else {
            return false;
        };
        // (the slow path calls the runtime, which reads and writes the context block)
        self.sync();
        let code = match &kind {
            Kind::Vector(c) | Kind::Compare(c) | Kind::General(c) => c.clone(),
        };
        for w in code {
            self.e(w);
        }
        // the result holds, and FPCR's modes are the defaults (RMode, FZ, DN clear)
        self.e(W::LocalGet(ok));
        self.ctx_load32(ctx::FPCR);
        self.e(W::I32Const(0x03c0_0000));
        self.e(W::I32And);
        self.e(W::I32Eqz);
        self.e(W::I32And);
        self.open_if(true);
        let wrote = match &kind {
            Kind::Vector(_) => 0,
            Kind::Compare(_) => FLAGS,
            Kind::General(_) if rd != 31 => 1 << rd,
            Kind::General(_) => 0,
        };
        match kind {
            Kind::Vector(_) => {
                self.ctx_addr();
                self.e(W::LocalGet(r));
                self.e(W::I64Store(ma(ctx::v(rd), 3)));
                self.ctx_addr();
                self.e(W::I64Const(0));
                self.e(W::I64Store(ma(ctx::v(rd) + 8, 3)));
            }
            Kind::Compare(_) => {
                self.ctx_addr();
                self.e(W::I32Const(fk::NZCV as i32));
                self.e(W::I32Store(ma(ctx::FK, 2)));
                self.ctx_addr();
                self.e(W::LocalGet(r));
                self.e(W::I64Store(ma(ctx::FR, 3)));
            }
            Kind::General(_) => {
                if rd != 31 {
                    self.ctx_addr();
                    self.e(W::LocalGet(r));
                    self.e(W::I64Store(ma(ctx::X + 8 * rd as u64, 3)));
                }
            }
        }
        self.ctx_addr();
        self.ctx_load32(ctx::FPSR);
        self.e(W::LocalGet(flags));
        self.e(W::I32Or);
        self.e(W::I32Store(ma(ctx::FPSR, 2)));
        self.e(W::Else);
        self.e(W::I32Const(i as i32));
        let at = self.cur_ip;
        self.push(TV::A(at));
        self.e(W::Call(F_FP));
        self.after_rt();
        self.close();
        // (both ways wrote the flags or the general register to the context block: the local is read again)
        self.valid &= !wrote;
        if wrote & FLAGS != 0 {
            self.known = None;
        }
        true
    }
    /// LD1 and ST1 of one to four registers, of one lane, LD1R: the structures of one element, as
    /// `simd::structures`. False: not one of these (nothing was emitted).
    fn vstruct(&mut self, i: u32) -> bool {
        use crate::fp::{bit, bits};
        // 0 Q 0011 0 single post L R Rm opcode size Rn Rt
        if i & 0xbe00_0000 != 0x0c00_0000 {
            return false;
        }
        let q = bit(i, 30) != 0;
        let l = bit(i, 22) != 0;
        let post = bit(i, 23) != 0;
        let single = bit(i, 24) != 0;
        let (rt, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let opcode = bits(i, 15, 12);
        let size = bits(i, 11, 10);
        if !post && rm != 0 {
            return false;
        }
        enum Form {
            Regs(u32),
            Lane { scale: u32, index: u32 },
            Replicate(u32),
        }
        let form = if !single {
            if bit(i, 21) != 0 {
                return false;
            }
            match opcode {
                0b0111 => Form::Regs(1),
                0b1010 => Form::Regs(2),
                0b0110 => Form::Regs(3),
                0b0010 => Form::Regs(4),
                _ => return false,
            }
        } else {
            // (one element: bit 13 of the opcode and R clear)
            if bit(i, 21) != 0 || opcode >> 1 & 1 != 0 {
                return false;
            }
            let s = bit(i, 12);
            match opcode >> 2 {
                0 => Form::Lane {
                    scale: 0,
                    index: (bit(i, 30) << 3) | (s << 2) | size,
                },
                1 if size & 1 == 0 => Form::Lane {
                    scale: 1,
                    index: (bit(i, 30) << 2) | (s << 1) | (size >> 1),
                },
                2 if size == 0 => Form::Lane {
                    scale: 2,
                    index: (bit(i, 30) << 1) | s,
                },
                2 if size == 1 && s == 0 => Form::Lane {
                    scale: 3,
                    index: bit(i, 30),
                },
                3 if l && s == 0 => Form::Replicate(size),
                _ => return false,
            }
        };
        self.fp_check();
        let base = if rn == 31 {
            self.sp_base()
        } else {
            Ops::x(self, rn)
        };
        let total: u64 = match form {
            Form::Regs(n) => {
                let bytes = if q { 16 } else { 8 };
                let addrs: Vec<TV> = (0..n)
                    .map(|k| self.plus(base, (k * bytes) as i64))
                    .collect();
                let regs: Vec<u32> = (0..n).map(|k| (rt + k) % 32).collect();
                if l {
                    if q {
                        let ts: Vec<u32> = addrs.iter().map(|&a| self.load128(a)).collect();
                        for (&r, t) in regs.iter().zip(ts) {
                            self.ctx_addr();
                            self.e(W::LocalGet(t));
                            self.e(W::V128Store(ma(ctx::v(r), 0)));
                        }
                    } else {
                        let vs: Vec<TV> = addrs
                            .iter()
                            .map(|&a| Ops::load(self, a, 8, Priv::Current, false))
                            .collect();
                        for (&r, v) in regs.iter().zip(vs) {
                            self.set_v_word(r, v);
                        }
                    }
                } else {
                    for (&r, &a) in regs.iter().zip(&addrs) {
                        if q {
                            self.store128(a, r);
                        } else {
                            let v = self.v_word(r, false);
                            Ops::store(self, a, 8, v, Priv::Current, false);
                        }
                    }
                }
                (n * bytes) as u64
            }
            Form::Lane { scale, index } => {
                let bytes = 1u32 << scale;
                let lane = index as u8;
                if l {
                    let v = Ops::load(self, base, bytes, Priv::Current, false);
                    self.ctx_addr();
                    self.ctx_addr();
                    self.e(W::V128Load(ma(ctx::v(rt), 0)));
                    self.push(v);
                    if bytes < 8 {
                        self.e(W::I32WrapI64);
                    }
                    self.e(match bytes {
                        1 => W::I8x16ReplaceLane(lane),
                        2 => W::I16x8ReplaceLane(lane),
                        4 => W::I32x4ReplaceLane(lane),
                        _ => W::I64x2ReplaceLane(lane),
                    });
                    self.e(W::V128Store(ma(ctx::v(rt), 0)));
                } else {
                    self.ctx_addr();
                    self.e(W::V128Load(ma(ctx::v(rt), 0)));
                    self.e(match bytes {
                        1 => W::I8x16ExtractLaneU(lane),
                        2 => W::I16x8ExtractLaneU(lane),
                        4 => W::I32x4ExtractLane(lane),
                        _ => W::I64x2ExtractLane(lane),
                    });
                    if bytes < 8 {
                        self.e(W::I64ExtendI32U);
                    }
                    let v = self.set64();
                    Ops::store(self, base, bytes, v, Priv::Current, false);
                }
                bytes as u64
            }
            Form::Replicate(size) => {
                let bytes = 1u32 << size;
                let v = Ops::load(self, base, bytes, Priv::Current, false);
                self.ctx_addr();
                self.push(v);
                if bytes < 8 {
                    self.e(W::I32WrapI64);
                }
                self.e(match bytes {
                    1 => W::I8x16Splat,
                    2 => W::I16x8Splat,
                    4 => W::I32x4Splat,
                    _ => W::I64x2Splat,
                });
                if !q {
                    self.e(W::V128Const(u64::MAX as i128));
                    self.e(W::V128And);
                }
                self.e(W::V128Store(ma(ctx::v(rt), 0)));
                bytes as u64
            }
        };
        if post {
            let off = if rm == 31 {
                TV::C(total)
            } else {
                Ops::x(self, rm)
            };
            self.push(base);
            self.push(off);
            self.e(W::I64Add);
            let a = self.set64();
            if rn == 31 {
                Ops::set_sp(self, a);
            } else {
                Ops::set_x(self, rn, a);
            }
        }
        true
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
        self.sp_cur = self.sp_of(v);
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
                // (the high half of the product, as x86's and RISC-V's: SMULH less each operand where the other is
                // negative)
                let (la, lb, t, u) = (self.t64(), self.t64(), self.t64(), self.t64());
                self.push(a);
                self.e(W::LocalSet(la));
                self.push(b);
                self.e(W::LocalSet(lb));
                let signed: &[(u32, u32)] = if op == Bin::SMulH {
                    &[(la, lb), (lb, la)]
                } else {
                    &[]
                };
                tm_engine::wasm::mul_high(self, la, lb, [t, u], signed);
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
        if let (Bin::Add | Bin::Sub, Width::W64, Some(o), TV::C(c), TV::L(l)) =
            (op, w, self.sp_of(a), b, r)
        {
            self.sp_prov.push((
                l,
                if op == Bin::Add {
                    o.wrapping_add(c as i64)
                } else {
                    o.wrapping_sub(c as i64)
                },
            ));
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
        if p == Priv::Current && self.direct(addr, size) {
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
            // (the look-up as any other access: nothing is SP-relative for it)
            let (prov, cur) = (std::mem::take(&mut self.sp_prov), self.sp_cur.take());
            let w = Ops::load(self, addr, size, p, false);
            (self.sp_prov, self.sp_cur) = (prov, cur);
            self.push(w);
            self.e(W::LocalSet(v));
            self.close();
            return TV::L(v);
        }
        let table = self.table_of(p);
        let v = self.t64();
        let e = self.tlb_hit(addr, size, table, false);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.e(match size {
            1 => W::I64Load8U(ga(0, 0)),
            2 => W::I64Load16U(ga(0, 0)),
            4 => W::I64Load32U(ga(0, 0)),
            _ => W::I64Load(ga(0, 0)),
        });
        self.e(W::LocalSet(v));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(Self::flags_of(size, p)));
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
    fn store(&mut self, addr: TV, size: u32, v: TV, p: Priv, aligned: bool) {
        if aligned {
            self.alignment(addr, size);
        }
        if p == Priv::Current && self.direct(addr, size) {
            self.has_store = true;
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
            let (prov, cur) = (std::mem::take(&mut self.sp_prov), self.sp_cur.take());
            Ops::store(self, addr, size, v, p, false);
            (self.sp_prov, self.sp_cur) = (prov, cur);
            self.close();
            return;
        }
        self.has_store = true;
        let table = self.table_of(p);
        let e = self.tlb_hit(addr, size, table, true);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.push(v);
        self.e(match size {
            1 => W::I64Store8(ga(0, 0)),
            2 => W::I64Store16(ga(0, 0)),
            4 => W::I64Store32(ga(0, 0)),
            _ => W::I64Store(ga(0, 0)),
        });
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(Self::flags_of(size, p)));
        self.push(v);
        if !self.glue_call(true) {
            self.e(W::Call(F_STORE));
            self.after_rt();
        }
        self.close();
    }
    fn load_exclusive(&mut self, addr: TV, size: u32, pair: bool) -> (TV, TV) {
        // One register (Linux's atomics and locks on Armv8.0: about 100,000 a second in a parallel build on two
        // processors): an atomic load and the monitor in the context block where the page is in the table
        // (`Base::load_reserved`); else, and a pair, the runtime
        if !pair {
            let table = self.tlb;
            let v = self.load_reserved(addr, size, table, ctx::MON);
            self.push(addr);
            self.e(W::I32Const(size as i32));
            self.e(W::Call(F_LDX));
            self.e(W::LocalSet(v));
            self.after_rt();
            self.close();
            return (TV::L(v), TV::C(0));
        }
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
        // (one register: a compare-and-exchange where the monitor is of this address, `Base::store_conditional`)
        if !pair {
            let table = self.tlb;
            let status = self.store_conditional(addr, size, lo, table, ctx::MON);
            self.push(addr);
            self.e(W::I32Const(size as i32));
            self.push(lo);
            self.push(hi);
            self.e(W::Call(F_STX));
            self.e(W::I64ExtendI32U);
            self.e(W::LocalSet(status));
            self.after_rt();
            self.close();
            return TV::L(status);
        }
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
    const LOCAL_KINDS: &'static [(u32, ValType)] = &LOCALS;

    fn insns(&self) -> &A64 {
        &self.set
    }
    fn terminal(&self, at: u64, i: &u32) -> bool {
        probe(*i, at, self.set.el0).terminal()
    }
    /// (a system call, SVC, and the return from an exception, ERET, change the level: the dispatcher runs them
    /// itself)
    fn reference_kind(&self, _at: u64, i: &u32) -> u32 {
        if *i & 0xffe0_001f == 0xd400_0001 {
            tm_engine::layout::step::SYSCALL
        } else if *i == super::ERET {
            tm_engine::layout::step::SYSRET
        } else {
            tm_engine::layout::step::REFERENCE
        }
    }
    fn effect(&self, at: u64, i: &u32) -> Effect {
        let info = probe(*i, at, self.set.el0);
        Effect {
            touched: info.uses | info.defs,
            defs: info.defs,
            resets: info.syncs || matches!(info.kind, Kind::Call(_) | Kind::CallInd),
        }
    }
    fn lower(&mut self, here: u64, i: u32, _after: Option<&u32>) -> Lowered {
        use tm_engine::flow::Flow as F;
        let (frames, mark) = (self.frames.len(), self.code.len());
        let before = (self.valid, self.dirty, self.known);
        self.n64 = 0;
        self.n32 = 0;
        self.nx = 0;
        self.unsupported = false;
        self.has_store = false;
        self.cur_ip = here;
        self.cur_insn = i;
        self.not = None;
        self.sp_prov.clear();
        self.sp_cur = self.sp_plan.as_ref().and_then(|p| p.get(&here).copied());
        let flow = match sys_op(i, self.set.el0) {
            Some(op) => {
                self.sys(op);
                Flow::Next
            }
            None if crate::step::is_fp_simd(i) => {
                if !self.vector(i) {
                    self.fp(i);
                }
                Flow::Next
            }
            None => crate::sem::exec(self, i, here),
        };
        if self.unsupported || matches!(flow, Flow::Other | Flow::Undefined) {
            // take the instruction's code back: the reference runs it
            self.base.take_back(mark);
            self.frames.truncate(frames);
            (self.valid, self.dirty, self.known) = before;
            return Lowered::Reference;
        }
        Lowered::Flow(match flow {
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
    fn slot_for(&mut self, t: u64) -> Option<(u32, u64)> {
        (self.slot_for)(t)
    }
    /// (the return address is in X30: a call puts nothing on the stack)
    const STACK: Option<tm_engine::flow::StackPlace> = Some(tm_engine::flow::StackPlace {
        sp: ctx::SP,
        call_push: 0,
        sok: L_SOK,
        sdelta: L_SDELTA,
        with_tables: false,
    });
    fn stack_use(&self, at: u64, i: &u32) -> tm_engine::stack::StackUse {
        stack_use(*i, at, self.set.el0)
    }
    fn set_plan(&mut self, p: tm_engine::stack::Plan) {
        self.sp_plan = Some(p.offs);
        self.sp_lo = p.lo;
        self.sp_hi = p.hi;
        self.sp_window = Some((p.below, p.above));
    }
    fn window(&self) -> Option<(i64, i64)> {
        self.sp_window
    }
}

/// What an AArch64 instruction does with SP, for the stack plan: the loads and stores of general registers (single,
/// pair) and of SIMD registers through SP and an immediate, with their writebacks; ADD and SUB of an immediate to SP;
/// RET ends the function. Any other write of SP refuses the plan.
pub fn stack_use(i: u32, at: u64, el0: bool) -> tm_engine::stack::StackUse {
    use crate::fp::{bit, bits};
    use tm_engine::stack::{Change, StackUse};
    let sx = |v: u32, n: u32| -> i64 { ((v as i64) << (64 - n)) >> (64 - n) };
    let none = StackUse::default();
    let info = probe(i, at, el0);
    let writes_sp = info.defs & SP != 0;
    if matches!(info.kind, Kind::Ret) {
        return StackUse {
            spans: Vec::new(),
            change: Change::Ends,
        };
    }
    // ADD, SUB (immediate), 64-bit, not setting flags: sf op 0 100010 sh imm12 Rn Rd
    if i & 0x5f80_0000 == 0x1100_0000 && bit(i, 31) == 1 {
        let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        if rd == 31 {
            if rn != 31 {
                return StackUse {
                    spans: Vec::new(),
                    change: Change::Refuse,
                };
            }
            let imm = (bits(i, 21, 10) as i64) << (12 * bit(i, 22));
            return StackUse {
                spans: Vec::new(),
                change: Change::By(if bit(i, 30) == 0 { imm } else { -imm }),
            };
        }
        return none;
    }
    // loads and stores (op0 x1x0)
    if bits(i, 27, 27) == 1 && bit(i, 25) == 0 && bits(i, 9, 5) == 31 {
        let simd = bit(i, 26) == 1;
        let span = |off: i64, n: i64| vec![(off, off + n)];
        match bits(i, 29, 27) {
            // pair
            0b101 => {
                let size: i64 = match (simd, bits(i, 31, 30)) {
                    (false, 0) | (true, 0) => 4,
                    (false, 1) => 4,
                    (false, 2) | (true, 1) => 8,
                    (true, 2) => 16,
                    _ => {
                        return StackUse {
                            spans: Vec::new(),
                            change: Change::Refuse,
                        };
                    }
                };
                let off = sx(bits(i, 21, 15), 7) * size;
                return match bits(i, 25, 23) {
                    0b000 | 0b010 => StackUse {
                        spans: span(off, 2 * size),
                        change: Change::None,
                    },
                    0b001 => StackUse {
                        spans: span(0, 2 * size),
                        change: Change::By(off),
                    },
                    0b011 => StackUse {
                        spans: span(off, 2 * size),
                        change: Change::By(off),
                    },
                    _ => StackUse {
                        spans: Vec::new(),
                        change: Change::Refuse,
                    },
                };
            }
            // single register
            0b111 => {
                let size: i64 = if simd && bits(i, 31, 30) == 0 && bit(i, 23) == 1 {
                    16
                } else {
                    1 << bits(i, 31, 30)
                };
                if bit(i, 24) == 1 {
                    let off = (bits(i, 21, 10) as i64) * size;
                    return StackUse {
                        spans: span(off, size),
                        change: Change::None,
                    };
                }
                if bit(i, 21) == 0 {
                    let off = sx(bits(i, 20, 12), 9);
                    return match bits(i, 11, 10) {
                        0b00 | 0b10 => StackUse {
                            spans: span(off, size),
                            change: Change::None,
                        },
                        0b01 => StackUse {
                            spans: span(0, size),
                            change: Change::By(off),
                        },
                        _ => StackUse {
                            spans: span(off, size),
                            change: Change::By(off),
                        },
                    };
                }
                // register offset: no span (looked up as any other access)
                return none;
            }
            _ => {}
        }
        // the structures (LD1 ... with a post-index) and the exclusive forms: a writeback of SP refuses
        if bit(i, 23) == 1 && bits(i, 29, 25) == 0b00110 {
            return StackUse {
                spans: Vec::new(),
                change: Change::Refuse,
            };
        }
        return none;
    }
    if writes_sp {
        return StackUse {
            spans: Vec::new(),
            change: Change::Refuse,
        };
    }
    none
}

/// The entries that structured control flow makes necessary are added to the unit: after this its entries are
/// final.
pub fn settle_entries(unit: &mut Unit, el0: bool) {
    tm_engine::unit::settle_entries(&A64 { el0 }, unit);
}

pub use tm_engine::flow::Emitted;

/// The module of some units' functions (function `k` exported as `f<k>`).
pub fn module(fns: &[&Emitted], m: tm_engine::wasm::Memories) -> Vec<u8> {
    tm_engine::wasm::units_module(fns, &RT_IMPORTS, &super::glue::glue_type, m)
}

/// A unit's function. `el0`: the unit runs at EL0. `table`: its table of entries by address, if it has indirect
/// jumps. `slot_for(t)`: the slot of the unit of a direct callee or
/// branch target outside the function, and the address its code was translated at.
#[allow(clippy::too_many_arguments)]
pub fn emit(
    unit: &mut Unit,
    el0: bool,
    slot: u32,
    tbase: u32,
    table: Option<EntryTable>,
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    guest64: bool,
) -> Emitted {
    let em = Emitter {
        base: Base::new(
            Places {
                t64: T64,
                n64: N64,
                t32: T32,
                n32: N32,
                tx: TX,
                // (the last is the scratch local of `vec::data`)
                nx: NX - 1,
                ctx: L_CTX,
                delta: L_DELTA,
            },
            guest64,
        ),
        tlb: TLB_OFF + el0 as u64 * TLB_BYTES,
        tlb_el0: TLB_OFF + TLB_BYTES,
        known: None,
        valid: 0,
        dirty: 0,
        cur_insn: 0,
        not: None,
        slot_for,
        tbase,
        set: A64 { el0 },
        sp_plan: None,
        sp_lo: 0,
        sp_hi: 0,
        sp_window: None,
        sp_cur: None,
        sp_prov: Vec::new(),
    };
    let placement = Placement {
        slot,
        tbase,
        table,
        user: el0,
        gotos: &[],
    };
    tm_engine::flow::assemble(em, unit, placement)
}

/// How a load or store of SIMD registers forms its address.
#[derive(Clone, Copy, Debug)]
enum Addr {
    /// the instruction's address plus this
    Literal(i64),
    /// the base register plus `off`; `post`: the access is at the base, `off` only written back; `wb`: the base
    /// is written back
    Imm {
        rn: u32,
        off: i64,
        post: bool,
        wb: bool,
    },
    /// the base plus an index register, extended and shifted
    Reg {
        rn: u32,
        rm: u32,
        ext: Ext,
        shift: u32,
    },
}

#[derive(Clone, Copy, Debug)]
enum Ext {
    Uxtw,
    Sxtw,
    X,
}

/// A load or store of one or two SIMD registers of `size` bytes, as `fp::load_store` decodes it.
#[derive(Clone, Copy, Debug)]
struct VMem {
    load: bool,
    size: u32,
    rt: u32,
    rt2: Option<u32>,
    addr: Addr,
}

impl VMem {
    fn of(i: u32) -> Option<VMem> {
        use crate::fp::{bit, bits};
        let sx = |v: u32, n: u32| -> i64 { ((v as i64) << (64 - n)) >> (64 - n) };
        // op0 x1x0 with V: loads and stores of SIMD registers; not the structures (0 Q 0011 0 ...)
        if bits(i, 27, 27) != 1 || bit(i, 25) != 0 || bit(i, 26) != 1 {
            return None;
        }
        if bit(i, 31) == 0 && bits(i, 29, 25) == 0b00110 {
            return None;
        }
        let rt = bits(i, 4, 0);
        let rn = bits(i, 9, 5);
        match bits(i, 29, 27) {
            0b011 if bits(i, 25, 24) == 0 => {
                let size = match bits(i, 31, 30) {
                    0 => 4,
                    1 => 8,
                    2 => 16,
                    _ => return None,
                };
                Some(VMem {
                    load: true,
                    size,
                    rt,
                    rt2: None,
                    addr: Addr::Literal(sx(bits(i, 23, 5), 19) << 2),
                })
            }
            0b101 => {
                let size: u32 = match bits(i, 31, 30) {
                    0 => 4,
                    1 => 8,
                    2 => 16,
                    _ => return None,
                };
                let mode = bits(i, 25, 23);
                if mode > 3 {
                    return None;
                }
                let off = sx(bits(i, 21, 15), 7) * size as i64;
                Some(VMem {
                    load: bit(i, 22) != 0,
                    size,
                    rt,
                    rt2: Some(bits(i, 14, 10)),
                    addr: Addr::Imm {
                        rn,
                        off,
                        post: mode == 0b001,
                        wb: mode == 0b001 || mode == 0b011,
                    },
                })
            }
            0b111 => {
                let (size, load): (u32, bool) = match (bits(i, 31, 30), bits(i, 23, 22)) {
                    (0, 0) => (1, false),
                    (0, 1) => (1, true),
                    (0, 2) => (16, false),
                    (0, 3) => (16, true),
                    (1, 0) => (2, false),
                    (1, 1) => (2, true),
                    (2, 0) => (4, false),
                    (2, 1) => (4, true),
                    (3, 0) => (8, false),
                    (3, 1) => (8, true),
                    _ => return None,
                };
                let scale = size.trailing_zeros();
                let addr = if bit(i, 24) != 0 {
                    Addr::Imm {
                        rn,
                        off: (bits(i, 21, 10) as i64) << scale,
                        post: false,
                        wb: false,
                    }
                } else if bit(i, 21) == 0 {
                    let off = sx(bits(i, 20, 12), 9);
                    match bits(i, 11, 10) {
                        0b00 => Addr::Imm {
                            rn,
                            off,
                            post: false,
                            wb: false,
                        },
                        0b01 => Addr::Imm {
                            rn,
                            off,
                            post: true,
                            wb: true,
                        },
                        0b11 => Addr::Imm {
                            rn,
                            off,
                            post: false,
                            wb: true,
                        },
                        _ => return None,
                    }
                } else if bits(i, 11, 10) == 0b10 {
                    let option = bits(i, 15, 13);
                    if option & 2 == 0 {
                        return None;
                    }
                    Addr::Reg {
                        rn,
                        rm: bits(i, 20, 16),
                        ext: match option {
                            0b010 => Ext::Uxtw,
                            0b110 => Ext::Sxtw,
                            _ => Ext::X,
                        },
                        shift: if bit(i, 12) != 0 { scale } else { 0 },
                    }
                } else {
                    return None;
                };
                Some(VMem {
                    load,
                    size,
                    rt,
                    rt2: None,
                    addr,
                })
            }
            _ => None,
        }
    }
}
