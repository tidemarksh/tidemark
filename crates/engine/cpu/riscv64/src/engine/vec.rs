//! RISC-V vector instructions that translated code computes itself, in wasm's SIMD instructions (the shared set,
//! `tm_engine::simd`), on the vector registers in the context block, for a vector configuration the emitter knows:
//! the instruction is translated for the `vtype` of the nearest `vsetvli` before it in the unit, and the code runs only
//! where `vtype` is that and `vstart` 0 (the emitter's guard); elsewhere the reference runs the instruction. `vl` is
//! read when the code runs: the elements from `vl` on are left as they were (tail undisturbed, which either policy
//! allows). Unmasked forms only, and no instruction that writes `vxsat` or `fflags`.
//!
//! `tests/rv_vec.rs` runs every form against the reference on random registers, configurations and lengths.

use tm_engine::simd::{Int, Lanes, int};
use wasm_encoder::{BlockType, Instruction as W, MemArg};

/// The locals a form works in: the context block's address and a temporary (i32); `vl` (i32, which the form loads);
/// the scalar operand of a `.vx` form, as the emitter loads it (i64); v128 temporaries.
#[derive(Clone, Copy, Debug)]
pub struct Locals {
    pub ctx: u32,
    pub c: u32,
    pub vl: u32,
    pub x: u32,
    pub t: [u32; 2],
}

/// Where the registers are: the offset of v0 (v1 at 16 bytes after it, ...) and of `vl` (u64) from `Locals::ctx`.
#[derive(Clone, Copy, Debug)]
pub struct Places {
    pub v: u64,
    pub vl: u64,
}

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

fn ma(offset: u64) -> MemArg {
    MemArg {
        offset,
        align: 3,
        memory_index: 0,
    }
}

/// The second operand of a lane operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    V(u32),
    X,
    I(i64),
}

/// What an arithmetic form does to each register of the group.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    /// vs2 op src
    Lane(Int),
    /// src - vs2
    Rsub,
    And,
    Or,
    Xor,
    /// vs2 shifted by src (a scalar)
    Shift(Int),
    /// src
    Move,
    /// the elements' indices
    Index,
}

/// A v128 of `v` in every lane.
fn splat_const(v: u64, l: Lanes) -> W<'static> {
    let n = l.bytes();
    let mut b = [0u8; 16];
    for k in 0..16 {
        b[k] = (v >> (8 * (k % n))) as u8;
    }
    W::V128Const(i128::from_le_bytes(b))
}

/// The lanes' indices plus `from`.
fn indices(from: u64, l: Lanes) -> W<'static> {
    let n = l.bytes();
    let mut b = [0u8; 16];
    for k in 0..16 {
        b[k] = ((from + (k / n) as u64) >> (8 * (k % n))) as u8;
    }
    W::V128Const(i128::from_le_bytes(b))
}

fn splat(out: &mut Vec<W<'static>>, l: Lanes) {
    out.push(match l {
        Lanes::I8 => W::I8x16Splat,
        Lanes::I16 => W::I16x8Splat,
        Lanes::I32 => W::I32x4Splat,
        Lanes::I64 => W::I64x2Splat,
    });
}

/// The scalar `x` (an i64 local) in every lane.
fn splat_x(out: &mut Vec<W<'static>>, x: u32, l: Lanes) {
    out.push(W::LocalGet(x));
    if l != Lanes::I64 {
        out.push(W::I32WrapI64);
    }
    splat(out, l);
}

/// The lanes of register `g` of a group (each register `n` elements) whose elements are below `vl`: all ones there,
/// zero elsewhere.
fn active(out: &mut Vec<W<'static>>, g: u32, l: Lanes, k: Locals) {
    let n = (16 / l.bytes()) as i32;
    out.push(indices(0, l));
    // min(max(vl - g * n, 0), n)
    out.extend([
        W::LocalGet(k.vl),
        W::I32Const(g as i32 * n),
        W::I32Sub,
        W::LocalTee(k.c),
        W::I32Const(0),
        W::LocalGet(k.c),
        W::I32Const(0),
        W::I32GtS,
        W::Select,
        W::LocalTee(k.c),
        W::I32Const(n),
        W::LocalGet(k.c),
        W::I32Const(n),
        W::I32LtS,
        W::Select,
    ]);
    if l == Lanes::I64 {
        out.push(W::I64ExtendI32U);
    }
    splat(out, l);
    // (the count fits every lane's width: at most 16)
    out.push(int(if l == Lanes::I64 { Int::LtS } else { Int::LtU }, l).unwrap());
}

fn load_v(out: &mut Vec<W<'static>>, r: u32, p: Places, k: Locals) {
    out.extend([W::LocalGet(k.ctx), W::V128Load(ma(p.v + 16 * r as u64))]);
}

/// `vl`, from the context block, into its local.
fn load_vl(out: &mut Vec<W<'static>>, p: Places, k: Locals) {
    out.extend([
        W::LocalGet(k.ctx),
        W::I64Load(ma(p.vl)),
        W::I32WrapI64,
        W::LocalSet(k.vl),
    ]);
}

/// The registers of a group of EMUL `lmul_log`.
fn regs(lmul_log: i32) -> u32 {
    1 << lmul_log.max(0)
}

/// A register group starts at a multiple of its size.
fn aligned(r: u32, lmul_log: i32) -> bool {
    r.is_multiple_of(regs(lmul_log))
}

/// The code of the vector arithmetic instruction `i` (OP-V) for SEW `8 << sew_log` and LMUL `2^lmul_log`: it reads
/// and writes the registers in the context block. None: not computed here (the reference runs it).
pub fn arith(i: u32, sew_log: i32, lmul_log: i32, p: Places, k: Locals) -> Option<Vec<W<'static>>> {
    let (f3, f6) = (bits(i, 14, 12), bits(i, 31, 26));
    let vm = bits(i, 25, 25) == 1;
    let (vd, vs1, vs2) = (bits(i, 11, 7), bits(i, 19, 15), bits(i, 24, 20));
    let l = Lanes::of_log2(sew_log as u32);
    if i & 0x7f != 0x57 || !vm {
        return None;
    }
    let src = match f3 {
        0 | 2 => Src::V(vs1),
        4 | 6 => Src::X,
        3 => Src::I(((vs1 as i64) << 59) >> 59),
        _ => return None,
    };
    let lane = |op: Int| int(op, l).map(|_| Op::Lane(op));
    let op = match (f3, f6) {
        (0 | 3 | 4, 0b000000) => lane(Int::Add)?,
        (0 | 4, 0b000010) => lane(Int::Sub)?,
        (3 | 4, 0b000011) => Op::Rsub,
        (0 | 4, 0b000100) => lane(Int::MinU)?,
        (0 | 4, 0b000101) => lane(Int::MinS)?,
        (0 | 4, 0b000110) => lane(Int::MaxU)?,
        (0 | 4, 0b000111) => lane(Int::MaxS)?,
        (0 | 3 | 4, 0b001001) => Op::And,
        (0 | 3 | 4, 0b001010) => Op::Or,
        (0 | 3 | 4, 0b001011) => Op::Xor,
        // vmv.v.v, vmv.v.x, vmv.v.i
        (0 | 3 | 4, 0b010111) if vs2 == 0 => Op::Move,
        (3 | 4, 0b100101) => Op::Shift(Int::Shl),
        (3 | 4, 0b101000) => Op::Shift(Int::ShrU),
        (3 | 4, 0b101001) => Op::Shift(Int::ShrS),
        (2 | 6, 0b100101) => lane(Int::Mul)?,
        // vid.v
        (2, 0b010100) if vs1 == 0b10001 && vs2 == 0 => Op::Index,
        (2, 0b000000) => return reduce_sum(vd, vs1, vs2, l, lmul_log, p, k),
        _ => return None,
    };
    // (a shift by an immediate takes it unsigned)
    let src = match (op, src) {
        (Op::Shift(_), Src::I(_)) => Src::I(vs1 as i64),
        _ => src,
    };
    let uses_vs2 = !matches!(op, Op::Move | Op::Index);
    if !aligned(vd, lmul_log)
        || (uses_vs2 && !aligned(vs2, lmul_log))
        || matches!(src, Src::V(r) if !aligned(r, lmul_log))
    {
        return None;
    }
    let mut out = Vec::new();
    load_vl(&mut out, p, k);
    let n = (16 / l.bytes()) as u64;
    for g in 0..regs(lmul_log) {
        out.push(W::LocalGet(k.ctx));
        let operand = |out: &mut Vec<W<'static>>| match src {
            Src::V(r) => load_v(out, r + g, p, k),
            Src::X => splat_x(out, k.x, l),
            Src::I(v) => out.push(splat_const(v as u64, l)),
        };
        match op {
            Op::Lane(o) => {
                load_v(&mut out, vs2 + g, p, k);
                operand(&mut out);
                out.push(int(o, l).unwrap());
            }
            Op::Rsub => {
                operand(&mut out);
                load_v(&mut out, vs2 + g, p, k);
                out.push(int(Int::Sub, l).unwrap());
            }
            Op::And | Op::Or | Op::Xor => {
                load_v(&mut out, vs2 + g, p, k);
                operand(&mut out);
                out.push(match op {
                    Op::And => W::V128And,
                    Op::Or => W::V128Or,
                    _ => W::V128Xor,
                });
            }
            Op::Shift(o) => {
                load_v(&mut out, vs2 + g, p, k);
                match src {
                    Src::X => out.extend([W::LocalGet(k.x), W::I32WrapI64]),
                    Src::I(v) => out.push(W::I32Const(v as i32)),
                    // (a per-lane shift: not here)
                    Src::V(_) => return None,
                }
                out.push(int(o, l).unwrap());
            }
            Op::Move => operand(&mut out),
            Op::Index => out.push(indices(g as u64 * n, l)),
        }
        load_v(&mut out, vd + g, p, k);
        active(&mut out, g, l, k);
        out.push(W::V128Bitselect);
        out.push(W::V128Store(ma(p.v + 16 * (vd + g) as u64)));
    }
    Some(out)
}

/// vredsum.vs: vd[0] = vs1[0] + the sum of vs2's elements below `vl` (vd's other elements as they were; with `vl` 0,
/// vd as it was).
fn reduce_sum(
    vd: u32,
    vs1: u32,
    vs2: u32,
    l: Lanes,
    lmul_log: i32,
    p: Places,
    k: Locals,
) -> Option<Vec<W<'static>>> {
    if !aligned(vs2, lmul_log) {
        return None;
    }
    let add = int(Int::Add, l).unwrap();
    let mut out = Vec::new();
    load_vl(&mut out, p, k);
    let [acc, _] = k.t;
    out.extend([W::V128Const(0), W::LocalSet(acc)]);
    for g in 0..regs(lmul_log) {
        out.push(W::LocalGet(acc));
        load_v(&mut out, vs2 + g, p, k);
        active(&mut out, g, l, k);
        out.push(W::V128And);
        out.push(add.clone());
        out.push(W::LocalSet(acc));
    }
    // the lanes added in halves, into lane 0
    let mut half = 8;
    while half >= l.bytes() {
        let rotate: [u8; 16] = std::array::from_fn(|b| ((b + half) % 16) as u8);
        out.extend([
            W::LocalGet(acc),
            W::LocalGet(acc),
            W::LocalGet(acc),
            W::I8x16Shuffle(rotate),
            add.clone(),
            W::LocalSet(acc),
        ]);
        half /= 2;
    }
    out.extend([W::LocalGet(k.vl), W::I32Const(0), W::I32GtS]);
    out.push(W::If(BlockType::Empty));
    out.push(W::LocalGet(k.ctx));
    out.push(W::LocalGet(acc));
    load_v(&mut out, vs1, p, k);
    out.push(add);
    load_v(&mut out, vd, p, k);
    // (lane 0 only)
    let lane0: [u8; 16] = std::array::from_fn(|b| if b < l.bytes() { 0xff } else { 0 });
    out.push(W::V128Const(i128::from_le_bytes(lane0)));
    out.push(W::V128Bitselect);
    out.push(W::V128Store(ma(p.v + 16 * vd as u64)));
    out.push(W::End);
    Some(out)
}

/// vmv.x.s of the instruction `i` for SEW `8 << sew_log`: element 0 of vs2, sign-extended, pushed (an i64); and the
/// register it goes to. None: not this instruction.
pub fn to_x(i: u32, sew_log: i32, p: Places, k: Locals) -> Option<(Vec<W<'static>>, u32)> {
    if i & 0xfe0f_f07f != 0x4200_2057 {
        return None;
    }
    let mut out = Vec::new();
    load_v(&mut out, bits(i, 24, 20), p, k);
    match sew_log {
        0 => out.extend([W::I8x16ExtractLaneS(0), W::I64ExtendI32S]),
        1 => out.extend([W::I16x8ExtractLaneS(0), W::I64ExtendI32S]),
        2 => out.extend([W::I32x4ExtractLane(0), W::I64ExtendI32S]),
        _ => out.push(W::I64x2ExtractLane(0)),
    }
    Some((out, bits(i, 11, 7)))
}

/// vmv.s.x of the instruction `i` for SEW `8 << sew_log`, the scalar in `Locals::x`: element 0 of vd is it if `vl`
/// is not 0. None: not this instruction.
pub fn from_x(i: u32, sew_log: i32, p: Places, k: Locals) -> Option<Vec<W<'static>>> {
    if i & 0xfff0_707f != 0x4200_6057 {
        return None;
    }
    let vd = bits(i, 11, 7);
    let mut out = Vec::new();
    load_vl(&mut out, p, k);
    out.extend([W::LocalGet(k.vl), W::I32Const(0), W::I32GtS]);
    out.push(W::If(BlockType::Empty));
    out.push(W::LocalGet(k.ctx));
    load_v(&mut out, vd, p, k);
    out.push(W::LocalGet(k.x));
    match sew_log {
        0 => out.extend([W::I32WrapI64, W::I8x16ReplaceLane(0)]),
        1 => out.extend([W::I32WrapI64, W::I16x8ReplaceLane(0)]),
        2 => out.extend([W::I32WrapI64, W::I32x4ReplaceLane(0)]),
        _ => out.push(W::I64x2ReplaceLane(0)),
    }
    out.push(W::V128Store(ma(p.v + 16 * vd as u64)));
    out.push(W::End);
    Some(out)
}

/// The lanes of register `g` of a group whose elements (of `eew_log`) are below `vl`, as in `active`: for the loads.
pub fn active_lanes(out: &mut Vec<W<'static>>, g: u32, eew_log: i32, k: Locals) {
    active(out, g, Lanes::of_log2(eew_log as u32), k)
}

/// `vl` into its local (for the loads and stores the emitter makes).
pub fn vl_local(out: &mut Vec<W<'static>>, p: Places, k: Locals) {
    load_vl(out, p, k)
}
