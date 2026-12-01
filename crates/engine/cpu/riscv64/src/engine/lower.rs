//! One RISC-V instruction as wasm, for a unit's function ([`tm_engine::flow`] assembles the rest).
//!
//! x1..x31 live in wasm locals for the whole activation of the unit; they are written to the context block only where
//! someone else must see them: at a call to another unit and when the unit leaves. The meaning of each integer
//! instruction is `crate::sem`, run on this emitter as its `Ops` backend: what it computes becomes wasm. Control flow
//! inside the unit is structured wasm control flow ([`tm_engine::shape`]). There are no flags to keep.
//!
//! The floating-point registers stay in the context block: loads, stores, moves and sign injections are done here,
//! the arithmetic by the shared forms (`tm_engine::fpa`) where they hold and the rounding is to nearest, ties to even,
//! else by the reference's meaning, called with its operands (`rt_fp`). The atomic instructions are the
//! reference's too (`rt_atomic`), and the CSRs (`rt_ref`, on the registers in the context block). The common vector
//! instructions are computed here in wasm's SIMD (`super::vec`, vsetvli, the unit-stride and whole-register loads and
//! stores) for the configuration of the vsetvli before them, where it holds; the others, and those where it does not,
//! are the reference's (`rt_ref`). What changes the translation or the level (a write of `satp`, SFENCE.VMA, ECALL,
//! SRET, WFI) is left to the reference: the unit leaves before it.

use wasm_encoder::{BlockType, Instruction as W, ValType};

use super::rt::{TLB_BYTES, TLB_OFF, ctx, why};
use super::{RvCode, Unit, decode};
use crate::ops::{Amo, Bin, Cmp, Fence, Flow, Ops, Un, W as Width};
use crate::probe::{ALL, Kind, probe};
use tm_engine::emit::{Base, Places};
use tm_engine::flow::{Effect, Locals, Lowered, Lowering, Placement, TB, TV};
use tm_engine::host::EXITED;
use tm_engine::wasm::{Sink, ga, ma};

pub use tm_engine::shape::EntryTable;

// locals: i64 (x1..x31 at L_X + r; the local of x0 is never named, and so never declared)
const L_X: u32 = 0;
/// the PC to leave in the context block
const L_PC: u32 = 32;
/// where the unit's code is mapped now, minus where it was when it was translated
const L_DELTA: u32 = 33;
const T64: u32 = 34;
/// (Almost every instruction needs a handful of temporaries; one that needs more is left to the reference. Each
/// local costs the compiler's first tier at every join of control flow, used or not.)
const N64: u32 = 24;
// locals: i32
const L_STATUS: u32 = T64 + N64;
const L_LEAVE: u32 = L_STATUS + 1;
const L_E: u32 = L_STATUS + 2;
/// which entry of the unit to continue at
const L_ENTRY: u32 = L_STATUS + 3;
/// set before a branch to a shared exit: why the unit is left
const L_WHY: u32 = L_STATUS + 4;
/// the start of this vCPU's block in linear memory
const L_CTX: u32 = L_STATUS + 5;
const T32: u32 = L_STATUS + 6;
const N32: u32 = 12;
// locals: v128 (the shared primitives' scratch)
const TX: u32 = T32 + N32;
const NX: u32 = 2;
/// the stack plan's: the stack window's page difference to the guest's memory (i64), and whether it was found (i32)
const L_SDELTA: u32 = TX + NX;
const L_SOK: u32 = L_SDELTA + 1;
/// f64: the floating-point forms' temporaries (`tm_engine::fpa::Locals`)
const TF: u32 = L_SOK + 1;
const LOCALS: [(u32, ValType); 6] = [
    (T64 + N64, ValType::I64),
    (6 + N32, ValType::I32),
    (NX, ValType::V128),
    (1, ValType::I64),
    (1, ValType::I32),
    (8, ValType::F64),
];

/// fflags (`fcsr`'s low bits) as the shared forms raise them: RISC-V decides tininess after rounding.
const FP_RULES: tm_engine::fpa::Rules = tm_engine::fpa::Rules {
    inexact: 1,
    underflow: 2,
    tiny_after_rounding: true,
};

// imported functions (after them comes the unit's own function)
pub(super) const F_LOAD: u32 = 0;
pub(super) const F_STORE: u32 = 1;
const F_SLOT: u32 = 2;
const F_ATOMIC: u32 = 3;
const F_REF: u32 = 4;
const F_ZERO: u32 = 5;
const F_FP: u32 = 6;

/// Names, parameters and results of the runtime functions a unit imports (module "rt"), in order (`rt.rs`'s
/// `rtr_*`, exported by the engine's module as `rt_*`).
pub const RT_IMPORTS: [(&str, &[ValType], &[ValType]); 7] = {
    use ValType::{I32, I64};
    [
        ("load", &[I64, I32], &[I64]),
        ("store", &[I64, I32, I64], &[]),
        ("slot", &[I64], &[I32]),
        ("atomic", &[I32, I64, I64, I64], &[I64]),
        ("ref", &[I32, I32, I64, I32], &[]),
        ("zero", &[I64, I32], &[]),
        ("fp", &[I32, I64, I64, I64], &[I64]),
    ]
};

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// The CSR `satp`, whose write changes the translation (left to the reference).
const SATP: u32 = 0x180;

/// A CSR instruction (CSRRW, CSRRS, CSRRC and their immediate forms).
fn is_csr(i: u32) -> bool {
    i & 0x7f == 0x73 && !matches!(bits(i, 14, 12), 0 | 4)
}

/// A floating-point instruction whose destination is an integer register: the comparisons, the conversions to
/// integers, FMV.X and FCLASS.
pub fn fp_writes_x(i: u32) -> bool {
    i & 0x7f == 0x53 && matches!(bits(i, 31, 27), 0b10100 | 0b11000 | 0b11100)
}

/// A floating-point instruction whose source is an integer register: the conversions from integers, FMV.F.X (not FLI,
/// whose rs1 field is a table index).
fn fp_reads_x(i: u32) -> bool {
    i & 0x7f == 0x53
        && (bits(i, 31, 27) == 0b11010 || (bits(i, 31, 27) == 0b11110 && bits(i, 24, 20) == 0))
}

/// Zawrs's WRS.NTO and WRS.STO: a wait for the reservation set that may end at once (translated code goes on: a
/// spin loop around it still sees the attention word, as any loop).
fn is_wrs(i: u32) -> bool {
    matches!(i, 0x00d0_0073 | 0x01d0_0073)
}

/// A system, floating-point or vector instruction (`crate::sem` says `Other` of it) that translated code does without
/// leaving: the floating-point and vector ones, FENCE.I, WRS, the CSR instructions but those of `satp`.
pub fn translated_other(i: u32) -> bool {
    crate::fp::is_fp(i)
        || crate::vec::is_vector(i)
        || i & 0x707f == 0x100f
        || is_wrs(i)
        || (is_csr(i) && bits(i, 31, 20) != SATP)
}

/// FLE (`rm` 0), FLT (1), FEQ (2) of the operands in i64 locals `a` and `b` (their bits): 1 or 0 into `l.r`; holds
/// unless either is a NaN.
fn compare(double: bool, rm: u32, a: u32, b: u32, l: tm_engine::fpa::Locals) -> Vec<W<'static>> {
    let [x, y, ..] = l.f;
    let mut out = Vec::new();
    for (from, to) in [(a, x), (b, y)] {
        out.push(W::LocalGet(from));
        if double {
            out.push(W::F64ReinterpretI64);
        } else {
            out.extend([W::I32WrapI64, W::F32ReinterpretI32, W::F64PromoteF32]);
        }
        out.push(W::LocalSet(to));
    }
    out.extend([
        W::LocalGet(x),
        W::LocalGet(y),
        [W::F64Le, W::F64Lt, W::F64Eq][rm as usize].clone(),
        W::I64ExtendI32U,
        W::LocalSet(l.r),
        W::I32Const(0),
        W::LocalSet(l.flags),
        W::LocalGet(x),
        W::LocalGet(x),
        W::F64Eq,
        W::LocalGet(y),
        W::LocalGet(y),
        W::F64Eq,
        W::I32And,
        W::LocalSet(l.ok),
    ]);
    out
}

/// What a floating-point instruction does with the integer registers (bits as `probe`'s).
fn fp_effect(i: u32) -> (u64, u64) {
    let (rd, rs1) = (bits(i, 11, 7), bits(i, 19, 15));
    let x = |r: u32| if r == 0 { 0 } else { 1u64 << r };
    match i & 0x7f {
        0x07 | 0x27 => (x(rs1), 0),
        _ if fp_writes_x(i) => (0, x(rd)),
        _ if fp_reads_x(i) => (x(rs1), 0),
        _ => (0, 0),
    }
}

pub struct Emitter<'a> {
    /// the code, the blocks, the temporaries, and the primitives every instruction set's emitter shares
    base: Base,
    /// offset, in the vCPU's block, of the table of remembered translations for this unit's level
    tlb: u64,
    /// Which locals hold the current value (bit r: x r), and which of those are newer than the context block. A
    /// register is loaded from the context when it is first used, and written back only if it was written.
    valid: u64,
    dirty: u64,
    /// the instruction being translated (a compressed one expanded), and its length
    cur_insn: u32,
    cur_len: u32,
    /// its bits as fetched
    cur_raw: u32,
    slot_for: &'a mut dyn FnMut(u64) -> Option<(u32, u64)>,
    /// where the module's region of the table starts (the glue functions are at `GLUE_BASE` and after, from it)
    tbase: u32,
    set: RvCode,
    /// the `vtype` each vector instruction is translated for (`vtypes`)
    vtypes: std::collections::HashMap<u64, u64>,
    /// The unit's stack plan (`tm_engine::stack`): per instruction address, sp minus the function's sp at its entry;
    /// the offsets the activation's one check covers; how far below and above sp at an entry the window lies
    sp_plan: Option<std::collections::HashMap<u64, i64>>,
    sp_lo: i64,
    sp_hi: i64,
    sp_window: Option<(i64, i64)>,
    /// sp's offset where code is being emitted, and the temporaries that are sp at the entry plus a known offset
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

impl Emitter<'_> {
    /// The value's low 32 bits as an i32, or the value as an i64, by the width.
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
    /// pop a value of the width (an i32 is sign-extended, as RV64's `*W` instructions write it) into a fresh i64
    /// temporary
    fn set_w(&mut self, w: Width) -> TV {
        if w == Width::W32 {
            self.e(W::I64ExtendI32S);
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
        for r in 1..32u64 {
            if bits & (1 << r) != 0 {
                self.ctx_load64(ctx::X + 8 * r);
                self.e(W::LocalSet(L_X + r as u32));
            }
        }
        self.valid |= bits;
    }
    /// Write these locals to the context block.
    fn store_bits(&mut self, bits: u64) {
        for r in 1..32u64 {
            if bits & (1 << r) != 0 {
                self.ctx_addr();
                self.e(W::LocalGet(L_X + r as u32));
                self.e(W::I64Store(ma(ctx::X + 8 * r, 3)));
            }
        }
    }
    /// The inline check of a load or a store missed, and the runtime function's own arguments are on the stack: pass
    /// along the registers not yet in the context block and where the instruction is, and call the glue function for
    /// that many values (`super::glue`): it throws if the access raises an exception or writes translated code, so
    /// nothing here checks after it. False: more registers are unwritten than the glue takes (nothing was emitted).
    fn glue_call(&mut self, store: bool) -> bool {
        use super::glue::{FIRST_GLUE_TYPE, glue_kind};
        use tm_engine::layout::{GLUE_BASE, GLUE_REGS};
        let regs = self.dirty as u32;
        let n = regs.count_ones();
        if n > GLUE_REGS {
            return false;
        }
        self.e(W::I32Const(regs as i32));
        let at = self.cur_ip;
        self.push(TV::A(at));
        for r in 1..32 {
            if regs & (1 << r) != 0 {
                self.e(W::LocalGet(L_X + r));
            }
        }
        let kind = glue_kind(store, n);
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
    /// x[r] (x0: zero).
    fn xr(&mut self, r: u32) -> TV {
        if r == 0 { TV::C(0) } else { Ops::x(self, r) }
    }
    /// x[r] = v (x0: dropped).
    fn set_xr(&mut self, r: u32, v: TV) {
        if r != 0 {
            Ops::set_x(self, r, v);
        }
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

    /// sp plus a known offset (from sp at the function's entry), if `v` is such a value.
    fn sp_of(&self, v: TV) -> Option<i64> {
        match v {
            TV::L(l) if l == L_X + 2 => self.sp_cur,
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

    /// A load of `size` bytes at `addr` through the inline table, or the runtime when it misses: its value in a fresh
    /// temporary, sign- or zero-extended.
    fn load_looked_up(&mut self, addr: TV, size: u32, signed: bool) -> TV {
        let table = self.tlb;
        let v = self.t64();
        let e = self.tlb_hit(addr, size, table, false);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.e(load_insn(size, signed));
        self.e(W::LocalSet(v));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(size as i32));
        let glued = self.glue_call(false);
        if !glued {
            self.e(W::Call(F_LOAD));
        }
        extend(self, size, signed);
        self.e(W::LocalSet(v));
        if !glued {
            self.after_rt();
        }
        self.close();
        TV::L(v)
    }
    /// A store of `size` bytes of `v` at `addr` through the inline table, or the runtime when it misses.
    fn store_looked_up(&mut self, addr: TV, size: u32, v: TV) {
        self.has_store = true;
        let table = self.tlb;
        let e = self.tlb_hit(addr, size, table, true);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.push(v);
        self.e(store_insn(size));
        self.e(W::Else);
        self.push(addr);
        self.e(W::I32Const(size as i32));
        self.push(v);
        if !self.glue_call(true) {
            self.e(W::Call(F_STORE));
            self.after_rt();
        }
        self.close();
    }

    /// The floating-point unit must be on (`sstatus.FS`): else the reference runs the instruction (and raises).
    fn fp_check(&mut self) {
        self.ctx_load32(ctx::FS);
        self.e(W::I32Eqz);
        self.open_if(false);
        self.bail();
        self.close();
    }
    fn f(&mut self, r: u32) -> TV {
        self.ctx_load64(ctx::F + 8 * r as u64);
        self.set64()
    }
    fn set_f(&mut self, r: u32, v: TV) {
        self.ctx_addr();
        self.push(v);
        self.e(W::I64Store(ma(ctx::F + 8 * r as u64, 3)));
    }
    /// A value of a format narrower than 64 bits as a register holds it (NaN-boxed).
    fn boxed(&mut self, v: TV, bytes: u32) -> TV {
        if bytes == 8 {
            return v;
        }
        self.push(v);
        self.e(W::I64Const(!((1u64 << (8 * bytes)) - 1) as i64));
        self.e(W::I64Or);
        self.set64()
    }
    /// A register's value as a format of `bytes` bytes reads it: its low bits if it is NaN-boxed, else the canonical
    /// NaN.
    fn unboxed(&mut self, v: TV, bytes: u32) -> TV {
        if bytes == 8 {
            return v;
        }
        let mask = (1u64 << (8 * bytes)) - 1;
        let nan = if bytes == 4 { 0x7fc0_0000 } else { 0x7e00 };
        self.push(v);
        self.e(W::I64Const(mask as i64));
        self.e(W::I64And);
        self.e(W::I64Const(nan));
        self.push(v);
        self.e(W::I64Const(mask as i64));
        self.e(W::I64Or);
        self.e(W::I64Const(-1));
        self.e(W::I64Eq);
        self.e(W::Select);
        self.set64()
    }

    /// A floating-point instruction.
    fn fp(&mut self, i: u32) {
        self.fp_check();
        let (rd, rs1, rs2, rs3) = (
            bits(i, 11, 7),
            bits(i, 19, 15),
            bits(i, 24, 20),
            bits(i, 31, 27),
        );
        let f3 = bits(i, 14, 12);
        match i & 0x7f {
            // FLH, FLW, FLD
            0x07 => {
                let bytes = 1 << f3;
                let base = self.xr(rs1);
                let a = self.plus(base, crate::sem::imm_i(i));
                let v = Ops::load(self, a, bytes, false);
                let v = self.boxed(v, bytes);
                self.set_f(rd, v);
            }
            // FSH, FSW, FSD
            0x27 => {
                let bytes = 1 << f3;
                let base = self.xr(rs1);
                let a = self.plus(base, crate::sem::imm_s(i));
                let v = self.f(rs2);
                Ops::store(self, a, bytes, v);
            }
            0x53 if matches!(rs3, 0b00100 | 0b11100 | 0b11110) && bits(i, 26, 25) != 3 => {
                let bytes = [4, 8, 2][bits(i, 26, 25) as usize];
                let sign = 1u64 << (8 * bytes - 1);
                match (rs3, f3, rs2) {
                    // FSGNJ, FSGNJN, FSGNJX
                    (0b00100, 0..=2, _) => {
                        let a = self.f(rs1);
                        let a = self.unboxed(a, bytes);
                        let b = if rs2 == rs1 {
                            a
                        } else {
                            let b = self.f(rs2);
                            self.unboxed(b, bytes)
                        };
                        self.push(a);
                        self.e(W::I64Const(!sign as i64));
                        self.e(W::I64And);
                        self.push(b);
                        if f3 == 1 {
                            self.e(W::I64Const(-1));
                            self.e(W::I64Xor);
                        }
                        if f3 == 2 {
                            self.push(a);
                            self.e(W::I64Xor);
                        }
                        self.e(W::I64Const(sign as i64));
                        self.e(W::I64And);
                        self.e(W::I64Or);
                        let r = self.set64();
                        let r = self.boxed(r, bytes);
                        self.set_f(rd, r);
                    }
                    // FMV.X.fmt: the register's low bits, sign-extended (not unboxed)
                    (0b11100, 0, 0) => {
                        let a = self.f(rs1);
                        let v = Ops::sext(self, a, 8 * bytes);
                        self.set_xr(rd, v);
                    }
                    // FMV.fmt.X
                    (0b11110, 0, 0) => {
                        let a = self.xr(rs1);
                        let v = if bytes == 8 {
                            a
                        } else {
                            self.push(a);
                            self.e(W::I64Const(!((1u64 << (8 * bytes)) - 1) as i64));
                            self.e(W::I64Or);
                            self.set64()
                        };
                        self.set_f(rd, v);
                    }
                    _ => self.fp_by_reference(i, rd, rs1, rs2, rs3),
                }
            }
            _ => {
                if !self.fparith(i) {
                    self.fp_by_reference(i, rd, rs1, rs2, rs3)
                }
            }
        }
    }
    /// Floating-point arithmetic translated code computes itself (`tm_engine::fpa`), where the rounding is to nearest,
    /// ties to even (the instruction's, or `frm`'s when it names the dynamic mode; a conversion to an integer: towards
    /// zero), the single-precision operands are NaN-boxed, and the form says its result holds; elsewhere the reference
    /// runs the instruction (called from here, as `fp_by_reference` does). False: not one of these (nothing was
    /// emitted).
    fn fparith(&mut self, i: u32) -> bool {
        use tm_engine::fpa::{self, Bin as F};
        let (rd, rs1, rs2, rs3) = (
            bits(i, 11, 7),
            bits(i, 19, 15),
            bits(i, 24, 20),
            bits(i, 31, 27),
        );
        let rm = bits(i, 14, 12);
        let fmt = bits(i, 26, 25);
        if fmt > 1 {
            return false;
        }
        let double = fmt == 1;
        // (what rounds needs the mode to nearest: the instruction's, or the dynamic one, looked at below)
        let rounds = match i & 0x7f {
            0x53 => match rs3 {
                0b00000..=0b00011 | 0b01011 => true,
                0b01000 => !double,
                0b11010 => rs2 >= 2 || !double,
                _ => false,
            },
            _ => true,
        };
        if rounds && !matches!(rm, 0 | 7) {
            return false;
        }
        /// Where the result goes
        enum To {
            F,
            X { wide: bool },
        }
        let ok = self.t32();
        let flags = self.t32();
        let r = self.t64();
        let l = fpa::Locals {
            f: std::array::from_fn(|k| TF + k as u32),
            r,
            flags,
            ok,
            rules: FP_RULES,
        };
        let (a, b, c) = (self.t64(), self.t64(), self.t64());
        // (the operands: which are floating-point registers of which width, which an integer register)
        let mut boxed: Vec<u32> = Vec::new();
        let f = |em: &mut Self, reg: u32, into: u32, single: bool, boxed: &mut Vec<u32>| {
            em.ctx_load64(ctx::F + 8 * reg as u64);
            em.e(W::LocalSet(into));
            if single {
                boxed.push(into);
            }
        };
        let (to, code) = match i & 0x7f {
            0x53 => match rs3 {
                0b00000..=0b00011 => {
                    let op = [F::Add, F::Sub, F::Mul, F::Div][rs3 as usize];
                    f(self, rs1, a, !double, &mut boxed);
                    f(self, rs2, b, !double, &mut boxed);
                    (To::F, fpa::binary(op, double, a, b, l))
                }
                0b01011 if rs2 == 0 => {
                    f(self, rs1, a, !double, &mut boxed);
                    (To::F, fpa::sqrt(double, a, l))
                }
                // FMIN, FMAX (no rounding)
                0b00101 if rm <= 1 => {
                    f(self, rs1, a, !double, &mut boxed);
                    f(self, rs2, b, !double, &mut boxed);
                    let op = if rm == 0 { F::MinNm } else { F::MaxNm };
                    (To::F, fpa::binary(op, double, a, b, l))
                }
                // FCVT.S.D (rounds), FCVT.D.S (exact)
                0b01000 if rs2 == 1 - fmt => {
                    f(self, rs1, a, double, &mut boxed);
                    (To::F, fpa::convert(double, a, l))
                }
                // FCVT.W, WU, L, LU: towards zero only (the instruction's mode)
                0b11000 if rs2 <= 3 && rm == 1 => {
                    f(self, rs1, a, !double, &mut boxed);
                    let wide = rs2 >= 2;
                    (
                        To::X { wide },
                        fpa::to_int(double, wide, rs2 & 1 == 0, a, l),
                    )
                }
                // FCVT.S/D.W, WU, L, LU
                0b11010 if rs2 <= 3 => {
                    let v = self.xr(rs1);
                    self.push(v);
                    self.e(W::LocalSet(a));
                    let wide = rs2 >= 2;
                    (To::F, fpa::from_int(double, wide, rs2 & 1 == 0, a, l))
                }
                // FLE, FLT, FEQ: holds unless either operand is a NaN (the reference raises NV for a signaling one,
                // FLT and FLE for any)
                0b10100 if rm <= 2 => {
                    f(self, rs1, a, !double, &mut boxed);
                    f(self, rs2, b, !double, &mut boxed);
                    (To::X { wide: true }, compare(double, rm, a, b, l))
                }
                _ => return false,
            },
            // FMADD, FMSUB, FNMSUB, FNMADD: rs1 * rs2 + rs3, each negated as the opcode says
            op @ (0x43 | 0x47 | 0x4b | 0x4f) => {
                f(self, rs1, a, !double, &mut boxed);
                f(self, rs2, b, !double, &mut boxed);
                f(self, rs3, c, !double, &mut boxed);
                let (neg_n, neg_a) = (op & 8 != 0, op & 4 != 0);
                (To::F, fpa::mul_add(double, neg_n, neg_a, a, b, c, l))
            }
            _ => return false,
        };
        for w in code {
            self.e(w);
        }
        // the result holds, the single-precision operands are NaN-boxed, and the dynamic mode is to nearest
        self.e(W::LocalGet(ok));
        for x in boxed {
            self.e(W::LocalGet(x));
            self.e(W::I64Const(32));
            self.e(W::I64ShrU);
            self.e(W::I64Const(0xffff_ffff));
            self.e(W::I64Eq);
            self.e(W::I32And);
        }
        if rounds && rm == 7 {
            self.ctx_load32(ctx::FCSR);
            self.e(W::I32Const(0xe0));
            self.e(W::I32And);
            self.e(W::I32Eqz);
            self.e(W::I32And);
        }
        self.open_if(true);
        match to {
            To::F => {
                let v = self.boxed(TV::L(r), if double { 8 } else { 4 });
                self.set_f(rd, v);
            }
            To::X { wide } => {
                // (a 32-bit result is sign-extended, as every RV64 W result)
                let v = if wide {
                    TV::L(r)
                } else {
                    Ops::sext(self, TV::L(r), 32)
                };
                self.set_xr(rd, v);
            }
        }
        self.ctx_addr();
        self.ctx_load32(ctx::FCSR);
        self.e(W::LocalGet(flags));
        self.e(W::I32Or);
        self.e(W::I32Store(ma(ctx::FCSR, 2)));
        self.e(W::Else);
        self.fp_by_reference(i, rd, rs1, rs2, rs3);
        self.close();
        true
    }
    /// The floating-point instruction by the reference's meaning, on its operands (`rt_fp`).
    fn fp_by_reference(&mut self, i: u32, rd: u32, rs1: u32, rs2: u32, rs3: u32) {
        let a = if fp_reads_x(i) {
            self.xr(rs1)
        } else {
            self.f(rs1)
        };
        let b = self.f(rs2);
        let c = if i & 0x7f != 0x53 {
            self.f(rs3)
        } else {
            TV::C(0)
        };
        self.e(W::I32Const(i as i32));
        self.push(a);
        self.push(b);
        self.push(c);
        self.e(W::Call(F_FP));
        let r = self.set64();
        self.after_rt();
        if fp_writes_x(i) {
            self.set_xr(rd, r);
        } else {
            self.set_f(rd, r);
        }
    }
    /// A CSR instruction: the reference runs it, called from here, on the registers in the context block; an
    /// interrupt it lets through makes the unit leave after it.
    fn csr(&mut self, i: u32) {
        self.sync();
        self.e(W::I32Const(i as i32));
        let (len, at) = (self.cur_len, self.cur_ip);
        self.e(W::I32Const(len as i32));
        self.push(TV::A(at));
        // (the floating-point CSRs: with the floating-point registers)
        let fp = matches!(bits(i, 31, 20), 1..=3);
        self.e(W::I32Const(fp as i32));
        self.e(W::Call(F_REF));
        self.after_rt();
        // (it may have written its destination: the registers are read from the context block again)
        self.valid = 0;
        let next = self.cur_ip.wrapping_add(self.cur_len as u64);
        self.attention_check(next);
    }
    /// A vector instruction, computed here where it may be, else by the reference (it may write an integer or a
    /// floating-point register: they are read from the context block again after it).
    fn vector(&mut self, i: u32) {
        self.sync();
        if !self.vector_inline(i) {
            self.vector_by_reference(i);
        }
        self.valid = 0;
    }
    /// The reference runs the vector instruction, called from here, on the registers in the context block.
    fn vector_by_reference(&mut self, i: u32) {
        self.e(W::I32Const(i as i32));
        let at = self.cur_ip;
        self.e(W::I32Const(4));
        self.push(TV::A(at));
        self.e(W::I32Const(1));
        self.e(W::Call(F_REF));
        self.after_rt();
    }
    /// The vector instruction computed here (`super::vec`), with the reference where the guard fails: the vector unit
    /// on, `vstart` 0, `vtype` the one the instruction is translated for, and for a load or a store its bytes on one
    /// page the inline table has. False: not one of these (nothing was emitted).
    fn vector_inline(&mut self, i: u32) -> bool {
        use super::vec;
        let (rd, rs1) = (bits(i, 11, 7), bits(i, 19, 15));
        if i & 0x707f == 0x7057 {
            return self.vsetvl(i);
        }
        let mem = matches!(i & 0x7f, 0x07 | 0x27);
        let whole = mem && bits(i, 27, 20) == 0b0000_1000 && bits(i, 28, 28) == 0;
        let vt = self.vtypes.get(&self.cur_ip).copied();
        let cfg = vt.and_then(crate::vec::decode_vtype);
        if cfg.is_none() && !whole {
            return false;
        }
        let (sew, lmul) = cfg.unwrap_or((0, 0));
        let k = vec::Locals {
            ctx: self.t32(),
            c: self.t32(),
            vl: self.t32(),
            x: self.t64(),
            t: [self.tx(), self.tx()],
        };
        let p = vec::Places {
            v: ctx::V,
            vl: ctx::VL,
        };
        self.ctx_addr();
        self.e(W::LocalSet(k.ctx));
        // the scalar operand (x0: 0)
        if rs1 == 0 {
            self.e(W::I64Const(0));
        } else {
            self.ctx_load64(ctx::X + 8 * rs1 as u64);
        }
        self.e(W::LocalSet(k.x));
        if mem {
            return self.vector_memory(i, whole, sew, lmul, vt, k, p);
        }
        enum Code {
            Regs(Vec<W<'static>>),
            X(Vec<W<'static>>, u32),
        }
        let code = if let Some((c, r)) = vec::to_x(i, sew, p, k) {
            Code::X(c, r)
        } else if let Some(c) = vec::from_x(i, sew, p, k) {
            Code::Regs(c)
        } else if let Some(c) = vec::arith(i, sew, lmul, p, k) {
            Code::Regs(c)
        } else {
            return false;
        };
        self.vector_guard(vt);
        self.open_if(true);
        match code {
            Code::Regs(c) => {
                for w in c {
                    self.e(w);
                }
            }
            Code::X(c, r) => {
                if r != 0 {
                    self.ctx_addr();
                    for w in c {
                        self.e(w);
                    }
                    self.e(W::I64Store(ma(ctx::X + 8 * r as u64, 3)));
                }
            }
        }
        self.e(W::Else);
        self.vector_by_reference(i);
        self.close();
        let _ = rd;
        true
    }
    /// The guard of a vector instruction translated for `vtype` (none: one that does not depend on it, which needs the
    /// unit on): an i32 pushed, 1 where the code may run.
    fn vector_guard(&mut self, vtype: Option<u64>) {
        match vtype {
            // (`vtype` in the context block is VTYPE_OFF while the unit is off)
            Some(vt) => {
                self.ctx_load64(ctx::VTYPE);
                self.e(W::I64Const(vt as i64));
                self.e(W::I64Eq);
            }
            None => {
                self.ctx_load32(ctx::VS);
                self.e(W::I32Const(0));
                self.e(W::I32Ne);
            }
        }
        self.ctx_load64(ctx::VSTART);
        self.e(W::I64Eqz);
        self.e(W::I32And);
    }
    /// vsetvli and vsetivli of a valid `vtype`: `vl` from the AVL and VLMAX, `vtype`, `vstart` 0, rd `vl`; with
    /// rd and rs1 x0, `vl` kept where it is within the new VLMAX (else the reference makes `vtype` ill). False: not
    /// one of these (nothing was emitted).
    fn vsetvl(&mut self, i: u32) -> bool {
        let (rd, rs1) = (bits(i, 11, 7), bits(i, 19, 15));
        let (vt, avl) = if bits(i, 31, 31) == 0 {
            (bits(i, 30, 20) as u64, None)
        } else if bits(i, 31, 30) == 3 {
            (bits(i, 29, 20) as u64, Some(rs1 as u64))
        } else {
            return false;
        };
        let Some((sew, lmul)) = crate::vec::decode_vtype(vt) else {
            return false;
        };
        let max = crate::vec::vlmax(sew, lmul);
        let keep = avl.is_none() && rs1 == 0 && rd == 0;
        let vl = self.t64();
        match avl {
            Some(a) => self.e(W::I64Const(a.min(max) as i64)),
            None if rs1 != 0 => {
                // min(x[rs1], VLMAX), unsigned
                let x = self.t64();
                self.ctx_load64(ctx::X + 8 * rs1 as u64);
                self.e(W::LocalTee(x));
                self.e(W::I64Const(max as i64));
                self.e(W::LocalGet(x));
                self.e(W::I64Const(max as i64));
                self.e(W::I64LtU);
                self.e(W::Select);
            }
            None if rd != 0 => self.e(W::I64Const(max as i64)),
            None => self.ctx_load64(ctx::VL),
        }
        self.e(W::LocalSet(vl));
        self.vector_guard(None);
        if keep {
            self.e(W::LocalGet(vl));
            self.e(W::I64Const(max as i64));
            self.e(W::I64LeU);
            self.e(W::I32And);
        }
        self.open_if(true);
        for (off, v) in [
            (ctx::VL, TV::L(vl)),
            (ctx::VTYPE, TV::C(vt)),
            (ctx::VSTART, TV::C(0)),
        ] {
            self.ctx_addr();
            self.push(v);
            self.e(W::I64Store(ma(off, 3)));
        }
        if rd != 0 {
            self.ctx_addr();
            self.e(W::LocalGet(vl));
            self.e(W::I64Store(ma(ctx::X + 8 * rd as u64, 3)));
        }
        self.e(W::Else);
        self.vector_by_reference(i);
        self.close();
        true
    }
    /// The unit-stride loads and stores (unmasked, one field) of EEW elements, and the whole-register ones, where
    /// their bytes are on one page the inline table has: as 16-byte accesses (a load's elements from `vl` on are left
    /// as they were; a unit-stride store only where `vl` is VLMAX and the registers are whole). False: not one of
    /// these (nothing was emitted).
    #[allow(clippy::too_many_arguments)]
    fn vector_memory(
        &mut self,
        i: u32,
        whole: bool,
        sew: i32,
        lmul: i32,
        vt: Option<u64>,
        k: super::vec::Locals,
        p: super::vec::Places,
    ) -> bool {
        let store = i & 0x7f == 0x27;
        let vd = bits(i, 11, 7);
        let nf = bits(i, 31, 29) + 1;
        let Some(eew) =
            [Some(0), None, None, None, None, Some(1), Some(2), Some(3)][bits(i, 14, 12) as usize]
        else {
            return false;
        };
        // (mop 0, vm 1, mew 0; lumop 0, one field: unit-stride; lumop 01000: whole registers)
        if bits(i, 27, 25) != 1 {
            return false;
        }
        let (regs, emul) = if whole {
            if !matches!(nf, 1 | 2 | 4 | 8) || !vd.is_multiple_of(nf) || (store && eew != 0) {
                return false;
            }
            (nf, 0)
        } else {
            let emul = eew - sew + lmul;
            if bits(i, 24, 20) != 0 || nf != 1 || !(-3..=3).contains(&emul) {
                return false;
            }
            let regs = 1u32 << emul.max(0);
            if !vd.is_multiple_of(regs) || (store && emul < 0) {
                return false;
            }
            (regs, emul)
        };
        let table = self.tlb;
        let addr = TV::L(k.x);
        let e = self.tlb_hit(addr, 16 * regs, table, store);
        self.vector_guard(if whole { None } else { vt });
        self.e(W::I32And);
        if store && !whole {
            // (all of the registers: vl is VLMAX)
            self.ctx_load64(ctx::VL);
            self.e(W::I64Const(crate::vec::vlmax(sew, lmul) as i64));
            self.e(W::I64Eq);
            self.e(W::I32And);
        }
        self.open_if(true);
        let mut code = Vec::new();
        if !whole && !store {
            super::vec::vl_local(&mut code, p, k);
        }
        for w in code {
            self.e(w);
        }
        for g in 0..regs {
            if store {
                self.has_store = true;
                self.tlb_address(addr, e, table);
                self.e(W::LocalGet(k.ctx));
                self.e(W::V128Load(ma(p.v + 16 * (vd + g) as u64, 3)));
                self.e(W::V128Store(ga(16 * g as u64, 0)));
            } else {
                self.e(W::LocalGet(k.ctx));
                self.tlb_address(addr, e, table);
                self.e(W::V128Load(ga(16 * g as u64, 0)));
                if !whole {
                    // (the elements from vl on as they were)
                    let mut c = Vec::new();
                    c.extend([
                        W::LocalGet(k.ctx),
                        W::V128Load(ma(p.v + 16 * (vd + g) as u64, 3)),
                    ]);
                    super::vec::active_lanes(&mut c, g, eew, k);
                    c.push(W::V128Bitselect);
                    for w in c {
                        self.e(w);
                    }
                }
                self.e(W::V128Store(ma(p.v + 16 * (vd + g) as u64, 3)));
            }
        }
        let _ = emul;
        self.e(W::Else);
        self.vector_by_reference(i);
        self.close();
        true
    }
    /// An atomic instruction (LR, SC, the AMOs, AMOCAS of up to 8 bytes) by the reference's meaning (`rt_atomic`):
    /// atomic with every other processor's.
    fn atomic(&mut self, i: u32) {
        self.has_store = true;
        let (rd, rs1, rs2) = (bits(i, 11, 7), bits(i, 19, 15), bits(i, 24, 20));
        let a = self.xr(rs1);
        let b = self.xr(rs2);
        let c = self.xr(rd);
        // AMOADD, AMOSWAP, AMOXOR, AMOAND, AMOOR of a word or a doubleword: wasm's atomic read-modify-write on the
        // guest's memory (sequentially consistent: at least what .aq and .rl ask), where the address is aligned and
        // the inline table lets the page be written (RAM, no translated code on it), as x86's LOCK instructions; else
        // the reference (the minimums and maximums, AMOCAS, Zabha's, and a misaligned or missing page)
        let wide = bits(i, 14, 12) == 3;
        // LR and SC of a word or a doubleword (Linux's locks and cmpxchg): an atomic load and the reservation in the
        // context block, a compare-and-exchange where the reservation is of this address (`Base::load_reserved`,
        // `store_conditional`, as AArch64's LDXR and STXR); else the reference
        let f5 = bits(i, 31, 27);
        if matches!(bits(i, 14, 12), 2 | 3) && (f5 == 0b00011 || (f5 == 0b00010 && rs2 == 0)) {
            let size = if wide { 8 } else { 4 };
            let table = self.tlb;
            let local = if f5 == 0b00010 {
                Base::load_reserved(self, a, size, table, ctx::MON)
            } else {
                Base::store_conditional(self, a, size, b, table, ctx::MON)
            };
            let r = self.atomic_call(i, a, b, c);
            self.push(r);
            self.e(W::LocalSet(local));
            self.close();
            // (LR.W's word sign-extended: the reference's is already)
            let v = if f5 == 0b00010 && !wide {
                self.e(W::LocalGet(local));
                self.e(W::I32WrapI64);
                self.e(W::I64ExtendI32S);
                self.set64()
            } else {
                TV::L(local)
            };
            self.set_xr(rd, v);
            return;
        }
        let op = match (bits(i, 14, 12), bits(i, 31, 27)) {
            (2 | 3, f5 @ (0b00000 | 0b00001 | 0b00100 | 0b01100 | 0b01000)) => Some(f5),
            _ => None,
        };
        if let Some(op) = op {
            let size = if wide { 8 } else { 4 };
            let table = self.tlb;
            let e = self.tlb_hit(a, size, table, true);
            self.push(a);
            self.e(W::I64Const(size as i64 - 1));
            self.e(W::I64And);
            self.e(W::I64Eqz);
            self.e(W::I32And);
            self.open_if(true);
            self.tlb_address(a, e, table);
            self.push(b);
            if !wide {
                self.e(W::I32WrapI64);
            }
            let m = ga(0, if wide { 3 } else { 2 });
            self.e(match (op, wide) {
                (0b00000, false) => W::I32AtomicRmwAdd(m),
                (0b00000, true) => W::I64AtomicRmwAdd(m),
                (0b00001, false) => W::I32AtomicRmwXchg(m),
                (0b00001, true) => W::I64AtomicRmwXchg(m),
                (0b00100, false) => W::I32AtomicRmwXor(m),
                (0b00100, true) => W::I64AtomicRmwXor(m),
                (0b01100, false) => W::I32AtomicRmwAnd(m),
                (0b01100, true) => W::I64AtomicRmwAnd(m),
                (_, false) => W::I32AtomicRmwOr(m),
                (_, true) => W::I64AtomicRmwOr(m),
            });
            // (a word's old value, sign-extended)
            if !wide {
                self.e(W::I64ExtendI32S);
            }
            let v = self.set64();
            self.set_xr(rd, v);
            self.e(W::Else);
            self.atomic_by_reference(i, rd, a, b, c);
            self.close();
            return;
        }
        self.atomic_by_reference(i, rd, a, b, c);
    }
    /// The atomic instruction by the reference's meaning (`rt_atomic`): atomic with every other processor's.
    fn atomic_by_reference(&mut self, i: u32, rd: u32, a: TV, b: TV, c: TV) {
        let v = self.atomic_call(i, a, b, c);
        self.set_xr(rd, v);
    }
    /// The atomic instruction's result by the reference (rd's value).
    fn atomic_call(&mut self, i: u32, a: TV, b: TV, c: TV) -> TV {
        self.e(W::I32Const(i as i32));
        self.push(a);
        self.push(b);
        self.push(c);
        self.e(W::Call(F_ATOMIC));
        let v = self.set64();
        self.after_rt();
        v
    }
    /// `a` plus a constant, as a value.
    fn plus(&mut self, a: TV, off: i64) -> TV {
        match a {
            TV::C(c) => TV::C(c.wrapping_add(off as u64)),
            TV::A(c) => TV::A(c.wrapping_add(off as u64)),
            _ if off == 0 => a,
            _ => Ops::bin(self, Bin::Add, Width::W64, a, TV::C(off as u64)),
        }
    }
}

fn load_insn(size: u32, signed: bool) -> W<'static> {
    match (size, signed) {
        (1, true) => W::I64Load8S(ga(0, 0)),
        (1, false) => W::I64Load8U(ga(0, 0)),
        (2, true) => W::I64Load16S(ga(0, 0)),
        (2, false) => W::I64Load16U(ga(0, 0)),
        (4, true) => W::I64Load32S(ga(0, 0)),
        (4, false) => W::I64Load32U(ga(0, 0)),
        _ => W::I64Load(ga(0, 0)),
    }
}

fn store_insn(size: u32) -> W<'static> {
    match size {
        1 => W::I64Store8(ga(0, 0)),
        2 => W::I64Store16(ga(0, 0)),
        4 => W::I64Store32(ga(0, 0)),
        _ => W::I64Store(ga(0, 0)),
    }
}

/// The value on the stack (zero-extended from `size` bytes) sign-extended, if `signed`.
fn extend(s: &mut impl Sink, size: u32, signed: bool) {
    if signed {
        match size {
            1 => s.e(W::I64Extend8S),
            2 => s.e(W::I64Extend16S),
            4 => s.e(W::I64Extend32S),
            _ => {}
        }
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
        if r == 2 {
            self.sp_cur = self.sp_of(v);
        }
        self.push(v);
        self.e(W::LocalSet(L_X + r));
        self.def(1 << r);
    }

    fn bin(&mut self, op: Bin, w: Width, a: TV, b: TV) -> TV {
        if let (TV::C(x), TV::C(y)) = (a, b) {
            return TV::C(crate::exec::bin_eval(op, w, x, y));
        }
        let w32 = w == Width::W32;
        let (zero, minus1) = if w32 {
            (W::I32Const(0), W::I32Const(-1))
        } else {
            (W::I64Const(0), W::I64Const(-1))
        };
        let ty = if w32 { ValType::I32 } else { ValType::I64 };
        let r = match op {
            Bin::MulH | Bin::MulHSU | Bin::MulHU => {
                // (the high half of the product, as x86's: less the other operand where a signed one is negative,
                // MULH both, MULHSU rs1)
                let (la, lb, t, u) = (self.t64(), self.t64(), self.t64(), self.t64());
                self.push(a);
                self.e(W::LocalSet(la));
                self.push(b);
                self.e(W::LocalSet(lb));
                let signed: &[(u32, u32)] = match op {
                    Bin::MulH => &[(la, lb), (lb, la)],
                    Bin::MulHSU => &[(la, lb)],
                    _ => &[],
                };
                tm_engine::wasm::mul_high(self, la, lb, [t, u], signed);
                self.set64()
            }
            Bin::DivU | Bin::RemU => {
                // by zero: all ones, or the dividend
                self.push_w(b, w);
                self.e(if w32 { W::I32Eqz } else { W::I64Eqz });
                self.e(W::If(BlockType::Result(ty)));
                if op == Bin::DivU {
                    self.e(minus1);
                } else {
                    self.push_w(a, w);
                }
                self.e(W::Else);
                self.push_w(a, w);
                self.push_w(b, w);
                self.e(match (op, w32) {
                    (Bin::DivU, true) => W::I32DivU,
                    (Bin::DivU, false) => W::I64DivU,
                    (_, true) => W::I32RemU,
                    _ => W::I64RemU,
                });
                self.e(W::End);
                self.set_w(w)
            }
            Bin::Div | Bin::Rem => {
                // by zero: all ones, or the dividend; the most negative number by -1: itself, remainder 0 (wasm traps
                // on both, and on the first's remainder)
                self.push_w(b, w);
                self.e(if w32 { W::I32Eqz } else { W::I64Eqz });
                self.e(W::If(BlockType::Result(ty)));
                if op == Bin::Div {
                    self.e(minus1.clone());
                } else {
                    self.push_w(a, w);
                }
                self.e(W::Else);
                self.push_w(b, w);
                self.e(minus1);
                self.e(if w32 { W::I32Eq } else { W::I64Eq });
                self.e(W::If(BlockType::Result(ty)));
                if op == Bin::Div {
                    self.e(zero);
                    self.push_w(a, w);
                    self.e(if w32 { W::I32Sub } else { W::I64Sub });
                } else {
                    self.e(zero);
                }
                self.e(W::Else);
                self.push_w(a, w);
                self.push_w(b, w);
                self.e(match (op, w32) {
                    (Bin::Div, true) => W::I32DivS,
                    (Bin::Div, false) => W::I64DivS,
                    (_, true) => W::I32RemS,
                    _ => W::I64RemS,
                });
                self.e(W::End);
                self.e(W::End);
                self.set_w(w)
            }
            Bin::ClMul | Bin::ClMulH | Bin::ClMulR => {
                // (Zbc: Linux's CRC32 with it in RVA23; a loop, as wasm has no carry-less multiply)
                use tm_engine::wasm::Carryless;
                let (la, lb, r, k) = (self.t64(), self.t64(), self.t64(), self.t64());
                self.push(a);
                self.e(W::LocalSet(la));
                self.push(b);
                self.e(W::LocalSet(lb));
                let part = match op {
                    Bin::ClMul => Carryless::Low,
                    Bin::ClMulH => Carryless::High,
                    _ => Carryless::Reversed,
                };
                tm_engine::wasm::carryless(self, la, lb, [r, k], part);
                self.set64()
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
                    (Bin::Or, true) => W::I32Or,
                    (Bin::Or, false) => W::I64Or,
                    (Bin::Xor, true) => W::I32Xor,
                    (Bin::Xor, false) => W::I64Xor,
                    // (wasm takes the amount modulo the width, as the architecture does)
                    (Bin::Sll, true) => W::I32Shl,
                    (Bin::Sll, false) => W::I64Shl,
                    (Bin::Srl, true) => W::I32ShrU,
                    (Bin::Srl, false) => W::I64ShrU,
                    (Bin::Sra, true) => W::I32ShrS,
                    (Bin::Sra, false) => W::I64ShrS,
                    (Bin::Rol, true) => W::I32Rotl,
                    (Bin::Rol, false) => W::I64Rotl,
                    (Bin::Ror, true) => W::I32Rotr,
                    (Bin::Ror, false) => W::I64Rotr,
                    (Bin::Mul, true) => W::I32Mul,
                    (Bin::Mul, false) => W::I64Mul,
                    _ => unreachable!(),
                });
                self.set_w(w)
            }
        };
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
            Un::Clz | Un::Ctz | Un::Cpop => {
                self.push_w(a, w);
                self.e(match (op, w32) {
                    (Un::Clz, true) => W::I32Clz,
                    (Un::Clz, false) => W::I64Clz,
                    (Un::Ctz, true) => W::I32Ctz,
                    (Un::Ctz, false) => W::I64Ctz,
                    (_, true) => W::I32Popcnt,
                    _ => W::I64Popcnt,
                });
                if w32 {
                    self.e(W::I64ExtendI32U);
                }
                self.set64()
            }
            Un::Rev8 => {
                let x = self.t64();
                self.push(a);
                self.e(W::LocalSet(x));
                self.swap_step(x, 8, 0x00ff_00ff_00ff_00ff);
                self.swap_step(x, 16, 0x0000_ffff_0000_ffff);
                self.e(W::LocalGet(x));
                self.e(W::I64Const(32));
                self.e(W::I64Rotl);
                self.e(W::LocalSet(x));
                TV::L(x)
            }
            Un::OrcB => {
                // each byte all ones if not zero: ((x & 0x7f..) + 0x7f..) | x, its top bits, spread over the byte
                let x = self.t64();
                self.push(a);
                self.e(W::LocalSet(x));
                self.e(W::LocalGet(x));
                self.e(W::I64Const(0x7f7f_7f7f_7f7f_7f7f));
                self.e(W::I64And);
                self.e(W::I64Const(0x7f7f_7f7f_7f7f_7f7f));
                self.e(W::I64Add);
                self.e(W::LocalGet(x));
                self.e(W::I64Or);
                self.e(W::I64Const(0x8080_8080_8080_8080u64 as i64));
                self.e(W::I64And);
                self.e(W::I64Const(7));
                self.e(W::I64ShrU);
                self.e(W::I64Const(0xff));
                self.e(W::I64Mul);
                self.set64()
            }
        }
    }
    fn sext(&mut self, a: TV, bits: u32) -> TV {
        if let TV::C(x) = a {
            return TV::C(crate::exec::sext(x, bits));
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
            Cmp::Lt => W::I64LtS,
            Cmp::Ge => W::I64GeS,
            Cmp::LtU => W::I64LtU,
            Cmp::GeU => W::I64GeU,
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

    fn load(&mut self, addr: TV, size: u32, signed: bool) -> TV {
        if self.direct(addr, size) {
            let v = self.t64();
            self.e(W::LocalGet(L_SOK));
            self.open_if(true);
            self.direct_address(addr);
            self.e(load_insn(size, signed));
            self.e(W::LocalSet(v));
            self.e(W::Else);
            let w = self.load_looked_up(addr, size, signed);
            self.push(w);
            self.e(W::LocalSet(v));
            self.close();
            return TV::L(v);
        }
        self.load_looked_up(addr, size, signed)
    }
    fn store(&mut self, addr: TV, size: u32, v: TV) {
        if self.direct(addr, size) {
            self.has_store = true;
            self.e(W::LocalGet(L_SOK));
            self.open_if(true);
            self.direct_address(addr);
            self.push(v);
            self.e(store_insn(size));
            self.e(W::Else);
            self.store_looked_up(addr, size, v);
            self.close();
            return;
        }
        self.store_looked_up(addr, size, v)
    }
    // (the atomic instructions do not come here: `Emitter::atomic` takes them first)
    fn load_reserved(&mut self, _addr: TV, _size: u32) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn store_conditional(&mut self, _addr: TV, _size: u32, _v: TV) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn amo(&mut self, _op: Amo, _addr: TV, _size: u32, _v: TV) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn cas(&mut self, _addr: TV, _size: u32, _expected: TV, _new: TV) -> TV {
        self.unsupported = true;
        TV::C(0)
    }
    fn zero_block(&mut self, addr: TV) {
        self.has_store = true;
        self.push(addr);
        let raw = self.cur_raw;
        self.e(W::I32Const(raw as i32));
        self.e(W::Call(F_ZERO));
        self.after_rt();
    }
    fn manage_block(&mut self, _addr: TV) {
        // (CBO.CLEAN, FLUSH, INVAL: rare, the reference's)
        self.unsupported = true;
    }
    fn fence(&mut self, _f: Fence) {
        self.e(W::AtomicFence);
    }
}

impl Lowering for Emitter<'_> {
    type Insns = RvCode;
    type Known = ();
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

    fn insns(&self) -> &RvCode {
        &self.set
    }
    fn terminal(&self, at: u64, raw: &u32) -> bool {
        match decode(*raw) {
            None => true,
            Some((i, len)) => !translated_other(i) && probe(i, len, at).terminal(),
        }
    }
    /// (a system call from U-mode, ECALL, and the return from a trap, SRET, change the level: the dispatcher runs
    /// them itself)
    fn reference_kind(&self, _at: u64, raw: &u32) -> u32 {
        match decode(*raw) {
            Some((0x0000_0073, _)) => tm_engine::layout::step::SYSCALL,
            Some((super::SRET, _)) => tm_engine::layout::step::SYSRET,
            _ => tm_engine::layout::step::REFERENCE,
        }
    }
    fn effect(&self, at: u64, raw: &u32) -> Effect {
        let Some((i, len)) = decode(*raw) else {
            return Effect {
                touched: 0,
                defs: 0,
                resets: false,
            };
        };
        if crate::fp::is_fp(i) {
            let (uses, defs) = fp_effect(i);
            return Effect {
                touched: uses | defs,
                defs,
                resets: false,
            };
        }
        if is_csr(i) || crate::vec::is_vector(i) {
            return Effect {
                touched: ALL,
                defs: ALL,
                resets: true,
            };
        }
        let info = probe(i, len, at);
        Effect {
            touched: info.uses | info.defs,
            defs: info.defs,
            resets: info.syncs || matches!(info.kind, Kind::Call(_) | Kind::CallInd),
        }
    }
    fn lower(&mut self, here: u64, raw: u32, _after: Option<&u32>) -> Lowered {
        use tm_engine::flow::Flow as F;
        let Some((i, len)) = decode(raw) else {
            return Lowered::Reference;
        };
        let (frames, mark) = (self.frames.len(), self.code.len());
        let before = (self.valid, self.dirty);
        self.n64 = 0;
        self.n32 = 0;
        self.nx = 0;
        self.unsupported = false;
        self.has_store = false;
        self.cur_ip = here;
        self.cur_insn = i;
        self.cur_len = len;
        self.cur_raw = raw;
        self.sp_prov.clear();
        self.sp_cur = self.sp_plan.as_ref().and_then(|p| p.get(&here).copied());
        let flow = if crate::fp::is_fp(i) {
            self.fp(i);
            Flow::Next
        } else if is_csr(i) && bits(i, 31, 20) != SATP {
            self.csr(i);
            Flow::Next
        } else if crate::vec::is_vector(i) {
            self.vector(i);
            Flow::Next
        } else if i & 0x707f == 0x100f || is_wrs(i) {
            // FENCE.I: translated code finds written code by itself
            Flow::Next
        } else if i & 0x7f == 0x2f && bits(i, 14, 12) <= 3 {
            self.atomic(i);
            Flow::Next
        } else {
            crate::sem::exec(self, i, len, here)
        };
        if self.unsupported || matches!(flow, Flow::Other | Flow::Undefined) {
            // take the instruction's code back: the reference runs it
            self.base.take_back(mark);
            self.frames.truncate(frames);
            (self.valid, self.dirty) = before;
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
    fn known(&self) {}
    fn set_known(&mut self, _k: ()) {}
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
    /// (the return address is in ra: a call puts nothing on the stack)
    const STACK: Option<tm_engine::flow::StackPlace> = Some(tm_engine::flow::StackPlace {
        sp: ctx::X + 16,
        call_push: 0,
        sok: L_SOK,
        sdelta: L_SDELTA,
        with_tables: false,
    });
    fn stack_use(&self, at: u64, raw: &u32) -> tm_engine::stack::StackUse {
        stack_use(*raw, at)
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

/// What a RISC-V instruction does with sp, for the stack plan: the loads and stores (integer and floating point)
/// through sp and an immediate; ADDI of an immediate to sp; a return ends the function. Any other write of sp refuses
/// the plan.
pub fn stack_use(raw: u32, at: u64) -> tm_engine::stack::StackUse {
    use tm_engine::stack::{Change, StackUse};
    let refuse = StackUse {
        spans: Vec::new(),
        change: Change::Refuse,
    };
    let Some((i, len)) = decode(raw) else {
        return StackUse::default();
    };
    let (rd, rs1, f3) = (bits(i, 11, 7), bits(i, 19, 15), bits(i, 14, 12));
    let span = |off: i64, n: i64| vec![(off, off + n)];
    match i & 0x7f {
        // ADDI sp, sp, imm
        0x13 if f3 == 0 && rd == 2 => {
            if rs1 != 2 {
                return refuse;
            }
            return StackUse {
                spans: Vec::new(),
                change: Change::By(crate::sem::imm_i(i)),
            };
        }
        // LB..LD, LBU..LWU
        0x03 if rs1 == 2 && f3 != 7 => {
            if rd == 2 {
                return refuse;
            }
            return StackUse {
                spans: span(crate::sem::imm_i(i), 1 << (f3 & 3)),
                change: Change::None,
            };
        }
        0x07 if rs1 == 2 && matches!(f3, 1..=3) => {
            return StackUse {
                spans: span(crate::sem::imm_i(i), 1 << f3),
                change: Change::None,
            };
        }
        0x23 if rs1 == 2 && f3 <= 3 => {
            return StackUse {
                spans: span(crate::sem::imm_s(i), 1 << f3),
                change: Change::None,
            };
        }
        0x27 if rs1 == 2 && matches!(f3, 1..=3) => {
            return StackUse {
                spans: span(crate::sem::imm_s(i), 1 << f3),
                change: Change::None,
            };
        }
        _ => {}
    }
    if crate::fp::is_fp(i) {
        return if fp_effect(i).1 & 4 != 0 {
            refuse
        } else {
            StackUse::default()
        };
    }
    // (a vector instruction's accesses are the reference's, outside the plan; one may write sp)
    if is_csr(i) || crate::vec::is_vector(i) {
        return if rd == 2 { refuse } else { StackUse::default() };
    }
    let info = probe(i, len, at);
    if matches!(info.kind, Kind::Ret) {
        return StackUse {
            spans: Vec::new(),
            change: Change::Ends,
        };
    }
    if info.defs & 4 != 0 {
        return refuse;
    }
    StackUse::default()
}

/// The `vtype` each vector instruction of the unit is translated for: that of the nearest vsetvli or vsetivli before
/// it by address (a vsetvl, whose `vtype` is a register's, leaves the ones after it without).
fn vtypes(unit: &Unit) -> std::collections::HashMap<u64, u64> {
    let mut all: Vec<(u64, u32)> = unit.blocks.iter().flat_map(|b| b.at()).collect();
    all.sort_unstable_by_key(|a| a.0);
    let mut out = std::collections::HashMap::new();
    let mut last = None;
    for (at, raw) in all {
        let Some((i, _)) = decode(raw) else { continue };
        if i & 0x707f == 0x7057 {
            last = if bits(i, 31, 31) == 0 {
                Some(bits(i, 30, 20) as u64)
            } else if bits(i, 31, 30) == 3 {
                Some(bits(i, 29, 20) as u64)
            } else {
                None
            };
        } else if crate::vec::is_vector(i)
            && let Some(v) = last
        {
            out.insert(at, v);
        }
    }
    out
}

/// The entries that structured control flow makes necessary are added to the unit: after this its entries are
/// final.
pub fn settle_entries(unit: &mut Unit) {
    tm_engine::unit::settle_entries(&RvCode, unit);
}

pub use tm_engine::flow::Emitted;

/// The module of some units' functions (function `k` exported as `f<k>`).
pub fn module(fns: &[&Emitted], m: tm_engine::wasm::Memories) -> Vec<u8> {
    tm_engine::wasm::units_module(fns, &RT_IMPORTS, &super::glue::glue_type, m)
}

/// A unit's function. `user`: the unit runs at U-mode. `table`: its table of entries by address, if it has indirect
/// jumps. `slot_for(t)`: the slot of the unit of a direct callee or branch target outside the function, and the
/// address its code was translated at.
pub fn emit(
    unit: &mut Unit,
    user: bool,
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
                nx: NX,
                ctx: L_CTX,
                delta: L_DELTA,
            },
            guest64,
        ),
        tlb: TLB_OFF + user as u64 * TLB_BYTES,
        valid: 0,
        dirty: 0,
        cur_insn: 0,
        cur_len: 4,
        cur_raw: 0,
        slot_for,
        tbase,
        set: RvCode,
        sp_plan: None,
        sp_lo: 0,
        sp_hi: 0,
        sp_window: None,
        sp_cur: None,
        sp_prov: Vec::new(),
        vtypes: vtypes(unit),
    };
    let placement = Placement {
        slot,
        tbase,
        table,
        user,
        gotos: &[],
    };
    tm_engine::flow::assemble(em, unit, placement)
}
