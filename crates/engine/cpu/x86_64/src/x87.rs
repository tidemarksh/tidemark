//! x87 floating point (80-bit, via rustc_apfloat) and the FPU/SSE state instructions (LDMXCSR, STMXCSR, FXSAVE,
//! FXRSTOR). These are rare, so every backend runs the same code here on an `Fpu`: the semantics compute the memory
//! address and call `Ops::x87`, which reaches `run` with the backend's `Fpu`.

use crate::flags::FlagKind;
use crate::ops::{Cond, Flow, Ops};
use crate::sem::{ea, put_reg};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use rustc_apfloat::ieee::{Double, Single, X87DoubleExtended as F80};
use rustc_apfloat::{Float, FloatConvert, Round};

/// Memory access used by the shared x87 code. Returns false on a fault.
/// The floating-point and vector register state the x87 / FXSAVE-family instructions work on.
///
/// The routines of this module take it as an argument: where it lives is the backend's choice. A backend that keeps
/// the XMM registers elsewhere (wasm locals, for instance) fills `xmm` and `mxcsr` before the state instructions
/// (FXSAVE, FXRSTOR, ...) and reads them back afterwards; the x87 instructions proper touch only the x87 fields.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Fpu {
    pub x87_cw: u16,
    /// status word without TOP (TOP is `x87_top`)
    pub x87_sw: u16,
    pub x87_top: u32,
    /// physical registers R0..R7 as 80-bit values (low 64 = significand, high 16 = sign and exponent)
    pub st: [[u64; 2]; 8],
    /// full tag word: two bits per physical register, 3 = empty
    pub x87_tag: u32,
    pub mxcsr: u32,
    pub xmm: [[u64; 2]; 16],
}

impl Default for Fpu {
    /// the state after FNINIT, with the reset value of MXCSR
    fn default() -> Self {
        Fpu {
            x87_cw: 0x37f,
            x87_sw: 0,
            x87_top: 0,
            st: [[0; 2]; 8],
            x87_tag: 0xffff,
            mxcsr: 0x1f80,
            xmm: [[0; 2]; 16],
        }
    }
}

pub trait X87Mem {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> bool;
    fn write(&mut self, addr: u64, buf: &[u8]) -> bool;
}

/// The part of the semantics: compute the address, call the backend, apply register results.
pub fn exec_x87<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    if !handled(i.mnemonic()) {
        return Flow::Unsupported;
    }
    // FCMOVcc: the condition is in EFLAGS (in the semantics); the move itself runs on the `Fpu` when it holds
    let cc = match i.mnemonic() {
        M::Fcmovb => Some(Cond::B),
        M::Fcmove => Some(Cond::E),
        M::Fcmovbe => Some(Cond::BE),
        M::Fcmovu => Some(Cond::P),
        M::Fcmovnb => Some(Cond::AE),
        M::Fcmovne => Some(Cond::NE),
        M::Fcmovnbe => Some(Cond::A),
        M::Fcmovnu => Some(Cond::NP),
        _ => None,
    };
    if let Some(cc) = cc {
        // the condition goes in the address argument: with an empty register the processor writes the
        // indefinite NaN whether the condition holds or not
        let c = o.cond(cc);
        let v = o.b2v(c);
        o.x87(i, Some(v));
        return Flow::Next;
    }
    let addr = if (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) {
        Some(ea(o, i))
    } else {
        None
    };
    let r = o.x87(i, addr);
    match i.mnemonic() {
        M::Fucomi | M::Fucomip | M::Fcomi | M::Fcomip => {
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, r, z);
        }
        M::Fnstsw if i.op_kind(0) == OpKind::Register => put_reg(o, 0, 2, false, r),
        _ => {}
    }
    Flow::Next
}

pub fn exec_state<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    let addr = Some(ea(o, i));
    o.x87(i, addr);
    Flow::Next
}

fn handled(m: Mnemonic) -> bool {
    use Mnemonic as M;
    matches!(
        m,
        M::Fld
            | M::Fldz
            | M::Fld1
            | M::Fild
            | M::Fst
            | M::Fstp
            | M::Fist
            | M::Fistp
            | M::Fisttp
            | M::Fxch
            | M::Fadd
            | M::Faddp
            | M::Fsub
            | M::Fsubp
            | M::Fsubr
            | M::Fsubrp
            | M::Fmul
            | M::Fmulp
            | M::Fdiv
            | M::Fdivp
            | M::Fdivr
            | M::Fdivrp
            | M::Fchs
            | M::Fabs
            | M::Fsqrt
            | M::Frndint
            | M::Fprem
            | M::Fprem1
            | M::Fucomi
            | M::Fucomip
            | M::Fcomi
            | M::Fcomip
            | M::Fucom
            | M::Fucomp
            | M::Fucompp
            | M::Fcom
            | M::Fcomp
            | M::Fcompp
            | M::Ftst
            | M::Fxam
            | M::Fnstsw
            | M::Fnstcw
            | M::Fldcw
            | M::Fninit
            | M::Fnclex
            | M::Wait
            | M::Ffree
            | M::Fincstp
            | M::Fdecstp
            | M::Fscale
            | M::Fiadd
            | M::Fimul
            | M::Fisub
            | M::Fisubr
            | M::Fidiv
            | M::Fidivr
            | M::Fnstenv
            | M::Fldenv
            | M::Fcmovb
            | M::Fcmove
            | M::Fcmovbe
            | M::Fcmovu
            | M::Fcmovnb
            | M::Fcmovne
            | M::Fcmovnbe
            | M::Fcmovnu
            | M::Ficom
            | M::Ficomp
            | M::Ffreep
            | M::Fstpnce
            | M::Fnop
            | M::Fndisi
            | M::Fneni
            | M::Fnsetpm
            | M::Fldl2e
            | M::Fldl2t
            | M::Fldlg2
            | M::Fldln2
            | M::Fldpi
            | M::Fnsave
            | M::Frstor
            | M::Fbld
            | M::Fbstp
            | M::Fxtract
            | M::F2xm1
            | M::Fyl2x
            | M::Fyl2xp1
            | M::Fptan
            | M::Fpatan
            | M::Fsin
            | M::Fcos
            | M::Fsincos
    )
}

/// the full tag word as FNSTENV / FNSAVE store it: 11 empty, else from the contents: 01 zero, 10 special (NaN,
/// infinity, denormal, unsupported encodings), 00 valid
fn full_tag(cpu: &Fpu) -> u16 {
    let mut t = 0u16;
    for p in 0..8 {
        let tag = if (cpu.x87_tag >> (2 * p)) & 3 == 3 {
            3
        } else {
            let (e, m) = (cpu.st[p][1] & 0x7fff, cpu.st[p][0]);
            if e == 0 && m == 0 {
                1
            } else if e == 0x7fff || e == 0 || m >> 63 == 0 {
                2
            } else {
                0
            }
        };
        t |= tag << (2 * p);
    }
    t
}

/// the FPU environment image: 14 bytes (16-bit operand size) or 28; the instruction and data pointers are stored as
/// zero (the host AMD processor stores them only with an exception pending)
fn env_image(cpu: &Fpu, small: bool) -> Vec<u8> {
    let (cw, sw, tw) = (cpu.x87_cw, status_word(cpu), full_tag(cpu));
    if small {
        let mut b = vec![0u8; 14];
        b[0..2].copy_from_slice(&cw.to_le_bytes());
        b[2..4].copy_from_slice(&sw.to_le_bytes());
        b[4..6].copy_from_slice(&tw.to_le_bytes());
        b
    } else {
        // the reserved upper halves of the control, status, tag and operand-selector words are written as ones (as
        // the host does)
        let mut b = vec![0u8; 28];
        for o in [2, 6, 10, 26] {
            b[o] = 0xff;
            b[o + 1] = 0xff;
        }
        b[0..2].copy_from_slice(&cw.to_le_bytes());
        b[4..6].copy_from_slice(&sw.to_le_bytes());
        b[8..10].copy_from_slice(&tw.to_le_bytes());
        b
    }
}

fn load_env(cpu: &mut Fpu, b: &[u8], small: bool) {
    let w = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let (cw, sw, tw) = if small {
        (w(0), w(2), w(4))
    } else {
        (w(0), w(4), w(8))
    };
    cpu.x87_cw = cw;
    cpu.x87_top = ((sw >> 11) & 7) as u32;
    cpu.x87_sw = sw & !0x3800;
    // only "empty" is kept: the other tags follow from the contents
    cpu.x87_tag = 0;
    for p in 0..8 {
        if (tw >> (2 * p)) & 3 == 3 {
            cpu.x87_tag |= 3 << (2 * p);
        }
    }
}

/// The square root of a positive finite 80-bit value, correctly rounded by `r` (rustc_apfloat has none). With the
/// mantissa normalized and the exponent made even, root = isqrt(M * 2^66) by the bit-pair recurrence (M < 2^65,
/// so the remainder fits in 128 bits); the root has 65 or 66 bits, the extra ones and the remainder round it.
fn sqrt80(x: F80, r: Round) -> F80 {
    let b = x.to_bits();
    let e = ((b >> 64) & 0x7fff) as i64;
    let mut m = b as u64;
    // value = m * 2^k
    let mut k = (if e == 0 { 1 } else { e }) - 16383 - 63;
    while m >> 63 == 0 {
        m <<= 1;
        k -= 1;
    }
    let big_m: u128 = if k & 1 != 0 {
        k -= 1;
        (m as u128) << 1
    } else {
        m as u128
    };
    // N = M << 66 has at most 131 bits: 66 bit pairs, the top ones from M
    let (mut root, mut rem) = (0u128, 0u128);
    for p in (0..66).rev() {
        // bits 2p+1, 2p of N = M << 66
        let pos = 2 * p as i64 - 66;
        let two = if pos >= 0 { (big_m >> pos) & 3 } else { 0 };
        rem = (rem << 2) | two;
        let trial = (root << 2) | 1;
        root <<= 1;
        if rem >= trial {
            rem -= trial;
            root |= 1;
        }
    }
    let nb = 128 - root.leading_zeros() as i64;
    let shift = nb - 64;
    let mut kept = (root >> shift) as u64;
    let rest = root & ((1u128 << shift) - 1);
    let guard = (rest >> (shift - 1)) & 1 == 1;
    let sticky = rest & ((1u128 << (shift - 1)) - 1) != 0 || rem != 0;
    let up = match r {
        Round::NearestTiesToEven => guard && (sticky || kept & 1 == 1),
        Round::TowardPositive => guard || sticky,
        _ => false,
    };
    let mut exp = 16383 + 63 + shift + (k - 66) / 2;
    if up {
        kept = kept.wrapping_add(1);
        if kept == 0 {
            kept = 1 << 63;
            exp += 1;
        }
    }
    F80::from_bits(((exp as u128) << 64) | kept as u128)
}

fn to_f64(x: F80) -> f64 {
    let mut li = false;
    let d: Double = x.convert(&mut li).value;
    f64::from_bits(d.to_bits() as u64)
}
fn of_f64(v: f64) -> F80 {
    let mut li = false;
    Double::from_bits(v.to_bits() as u128)
        .convert(&mut li)
        .value
}

fn f80(cpu: &Fpu, i: usize) -> F80 {
    let p = ((cpu.x87_top as usize) + i) & 7;
    F80::from_bits(((cpu.st[p][1] as u128 & 0xffff) << 64) | cpu.st[p][0] as u128)
}
fn set_f80(cpu: &mut Fpu, i: usize, v: F80) {
    let p = ((cpu.x87_top as usize) + i) & 7;
    let b = v.to_bits();
    cpu.st[p] = [b as u64, ((b >> 64) & 0xffff) as u64];
    cpu.x87_tag &= !(3 << (2 * p));
}
/// the QNaN "real indefinite" of the masked invalid-operation response
const INDEF: [u64; 2] = [0xc000_0000_0000_0000, 0xffff];
fn indef() -> F80 {
    F80::from_bits(((INDEF[1] as u128) << 64) | INDEF[0] as u128)
}
fn is_empty(cpu: &Fpu, i: usize) -> bool {
    (cpu.x87_tag >> (2 * ((cpu.x87_top as usize + i) & 7))) & 3 == 3
}
/// masked stack fault: IE and SF (C1 = 1 for overflow)
fn stack_fault_flags(cpu: &mut Fpu, overflow: bool) {
    cpu.x87_sw |= 0x41;
    if overflow {
        cpu.x87_sw |= 0x200
    } else {
        cpu.x87_sw &= !0x200
    }
}
fn push(cpu: &mut Fpu, v: F80) {
    cpu.x87_top = (cpu.x87_top + 7) & 7;
    // stack overflow (the new top in use): the indefinite NaN instead
    if !is_empty(cpu, 0) {
        stack_fault_flags(cpu, true);
        set_raw(cpu, 0, INDEF);
        return;
    }
    set_f80(cpu, 0, v);
}
/// register contents as raw 80-bit patterns (loads, stores and moves copy bits without conversion)
fn raw(cpu: &Fpu, i: usize) -> [u64; 2] {
    cpu.st[((cpu.x87_top as usize) + i) & 7]
}
fn set_raw(cpu: &mut Fpu, i: usize, v: [u64; 2]) {
    let p = ((cpu.x87_top as usize) + i) & 7;
    cpu.st[p] = [v[0], v[1] & 0xffff];
    cpu.x87_tag &= !(3 << (2 * p));
}
fn push_raw(cpu: &mut Fpu, v: [u64; 2]) {
    cpu.x87_top = (cpu.x87_top + 7) & 7;
    if !is_empty(cpu, 0) {
        stack_fault_flags(cpu, true);
        set_raw(cpu, 0, INDEF);
        return;
    }
    set_raw(cpu, 0, v);
}

/// encodings the x87 rejects as operands (unnormals, pseudo-NaN, pseudo-infinity: exponent nonzero, integer bit 0)
fn unsupported(v: F80) -> bool {
    let b = v.to_bits();
    (b >> 64) & 0x7fff != 0 && (b >> 63) & 1 == 0
}
fn quiet(v: F80) -> F80 {
    F80::from_bits(v.to_bits() | (1u128 << 62))
}
/// x87 NaN rules for two operands: one NaN: it (quieted); two: the QNaN over the SNaN, else the larger significand
fn nan_pick(x: F80, y: F80) -> F80 {
    match (x.is_nan(), y.is_nan()) {
        (true, false) => quiet(x),
        (false, true) => quiet(y),
        _ => {
            let (xs, ys) = (x.is_signaling(), y.is_signaling());
            if xs && !ys {
                return quiet(y);
            }
            if ys && !xs {
                return quiet(x);
            }
            let m = (1u128 << 63) - 1;
            if x.to_bits() & m >= y.to_bits() & m {
                quiet(x)
            } else {
                quiet(y)
            }
        }
    }
}
/// a binary operation with the x87 rules for special operands: unsupported encodings and invalid operations give the
/// indefinite NaN, NaN operands propagate
fn arith(x: F80, y: F80, f: impl Fn(F80, F80) -> F80) -> F80 {
    if unsupported(x) || unsupported(y) {
        return indef();
    }
    if x.is_nan() || y.is_nan() {
        return nan_pick(x, y);
    }
    let v = f(x, y);
    if v.is_nan() { indef() } else { v }
}
/// The stack registers (relative to TOP) an instruction reads.
fn reads(i: &Instruction, mem: bool) -> Vec<usize> {
    use Mnemonic as Mn;
    let two = |n: u32| if i.op_count() > n { sti(i, n) } else { 1 };
    match i.mnemonic() {
        Mn::Fadd | Mn::Fsub | Mn::Fsubr | Mn::Fmul | Mn::Fdiv | Mn::Fdivr if !mem => {
            vec![sti(i, 0), sti(i, 1)]
        }
        Mn::Fadd
        | Mn::Fsub
        | Mn::Fsubr
        | Mn::Fmul
        | Mn::Fdiv
        | Mn::Fdivr
        | Mn::Fiadd
        | Mn::Fisub
        | Mn::Fisubr
        | Mn::Fimul
        | Mn::Fidiv
        | Mn::Fidivr => vec![0],
        Mn::Faddp | Mn::Fsubp | Mn::Fsubrp | Mn::Fmulp | Mn::Fdivp | Mn::Fdivrp => {
            vec![if i.op_count() > 0 { sti(i, 0) } else { 1 }, 0]
        }
        Mn::Fcom | Mn::Fcomp | Mn::Fucom | Mn::Fucomp => {
            if mem {
                vec![0]
            } else {
                vec![0, two(1)]
            }
        }
        Mn::Fcompp
        | Mn::Fucompp
        | Mn::Fprem
        | Mn::Fprem1
        | Mn::Fscale
        | Mn::Fyl2x
        | Mn::Fyl2xp1
        | Mn::Fpatan => vec![0, 1],
        Mn::Ficom | Mn::Ficomp | Mn::Ftst => vec![0],
        Mn::Fcomi | Mn::Fcomip | Mn::Fucomi | Mn::Fucomip => vec![0, sti(i, 1)],
        Mn::Fld if !mem => vec![sti(i, 0)],
        Mn::Fst
        | Mn::Fstp
        | Mn::Fist
        | Mn::Fistp
        | Mn::Fisttp
        | Mn::Fbstp
        | Mn::Fstpnce
        | Mn::Fchs
        | Mn::Fabs
        | Mn::Fsqrt
        | Mn::Frndint
        | Mn::Fxtract
        | Mn::F2xm1
        | Mn::Fsin
        | Mn::Fcos
        | Mn::Fptan
        | Mn::Fsincos => vec![0],
        Mn::Fxch => vec![0, two(1)],
        Mn::Fcmovb
        | Mn::Fcmove
        | Mn::Fcmovbe
        | Mn::Fcmovu
        | Mn::Fcmovnb
        | Mn::Fcmovne
        | Mn::Fcmovnbe
        | Mn::Fcmovnu => vec![0, sti(i, 1)],
        _ => vec![],
    }
}

/// The masked response to a stack underflow (an empty register read): the indefinite NaN in the destination, the
/// "unordered" result for compares, the indefinite value in memory for stores; pops and pushes as usual.
fn underflow<M: X87Mem>(
    cpu: &mut Fpu,
    m: &mut M,
    i: &Instruction,
    addr: Option<u64>,
) -> Result<u64, ()> {
    use Mnemonic as Mn;
    stack_fault_flags(cpu, false);
    let a = addr.unwrap_or(0);
    match i.mnemonic() {
        Mn::Fadd
        | Mn::Fsub
        | Mn::Fsubr
        | Mn::Fmul
        | Mn::Fdiv
        | Mn::Fdivr
        | Mn::Fiadd
        | Mn::Fisub
        | Mn::Fisubr
        | Mn::Fimul
        | Mn::Fidiv
        | Mn::Fidivr => {
            let d = if addr.is_some() { 0 } else { sti(i, 0) };
            set_raw(cpu, d, INDEF);
        }
        Mn::Faddp | Mn::Fsubp | Mn::Fsubrp | Mn::Fmulp | Mn::Fdivp | Mn::Fdivrp => {
            let d = if i.op_count() > 0 { sti(i, 0) } else { 1 };
            set_raw(cpu, d, INDEF);
            pop(cpu);
        }
        Mn::Fcom
        | Mn::Fcomp
        | Mn::Fucom
        | Mn::Fucomp
        | Mn::Fcompp
        | Mn::Fucompp
        | Mn::Ficom
        | Mn::Ficomp
        | Mn::Ftst => {
            cpu.x87_sw = (cpu.x87_sw & !0x4700) | 0x4500;
            match i.mnemonic() {
                Mn::Fcomp | Mn::Fucomp | Mn::Ficomp => pop(cpu),
                Mn::Fcompp | Mn::Fucompp => {
                    pop(cpu);
                    pop(cpu)
                }
                _ => {}
            }
        }
        Mn::Fcomi | Mn::Fcomip | Mn::Fucomi | Mn::Fucomip => {
            if matches!(i.mnemonic(), Mn::Fcomip | Mn::Fucomip) {
                pop(cpu);
            }
            return Ok(0x45);
        }
        Mn::Fld => push_raw(cpu, INDEF),
        Mn::Fst | Mn::Fstp | Mn::Fstpnce => {
            if addr.is_some() {
                let ok = match i.memory_size() {
                    iced_x86::MemorySize::Float32 => m.write(a, &0xffc0_0000u32.to_le_bytes()),
                    iced_x86::MemorySize::Float64 => {
                        m.write(a, &0xfff8_0000_0000_0000u64.to_le_bytes())
                    }
                    _ => {
                        let mut b = [0u8; 10];
                        b[..8].copy_from_slice(&INDEF[0].to_le_bytes());
                        b[8..].copy_from_slice(&0xffffu16.to_le_bytes());
                        m.write(a, &b)
                    }
                };
                if !ok {
                    return Err(());
                }
            } else {
                set_raw(cpu, sti(i, 0), INDEF);
            }
            if i.mnemonic() != Mn::Fst {
                pop(cpu);
            }
        }
        Mn::Fist | Mn::Fistp | Mn::Fisttp => {
            let bits = i.memory_size().size() * 8;
            if !m.write(a, &(1u64 << (bits - 1)).to_le_bytes()[..bits / 8]) {
                return Err(());
            }
            if i.mnemonic() != Mn::Fist {
                pop(cpu);
            }
        }
        Mn::Fbstp => {
            let mut b = [0u8; 10];
            b[7] = 0xc0;
            b[8] = 0xff;
            b[9] = 0xff;
            if !m.write(a, &b) {
                return Err(());
            }
            pop(cpu);
        }
        Mn::Fxch => {
            let k = if i.op_count() > 1 { sti(i, 1) } else { 1 };
            let x = if is_empty(cpu, 0) { INDEF } else { raw(cpu, 0) };
            let y = if is_empty(cpu, k) { INDEF } else { raw(cpu, k) };
            set_raw(cpu, 0, y);
            set_raw(cpu, k, x);
        }
        Mn::Fxtract | Mn::Fptan | Mn::Fsincos => {
            set_raw(cpu, 0, INDEF);
            push_raw(cpu, INDEF);
        }
        Mn::Fyl2x | Mn::Fyl2xp1 | Mn::Fpatan => {
            set_raw(cpu, 1, INDEF);
            pop(cpu);
        }
        _ => set_raw(cpu, 0, INDEF),
    }
    Ok(0)
}
fn pop(cpu: &mut Fpu) {
    let p = cpu.x87_top as usize & 7;
    cpu.x87_tag |= 3 << (2 * p);
    cpu.x87_top = (cpu.x87_top + 1) & 7;
}
fn round(cpu: &Fpu) -> Round {
    match (cpu.x87_cw >> 10) & 3 {
        0 => Round::NearestTiesToEven,
        1 => Round::TowardNegative,
        2 => Round::TowardPositive,
        _ => Round::TowardZero,
    }
}
fn sti(i: &Instruction, n: u32) -> usize {
    i.op_register(n).number()
}

fn read_mem<M: X87Mem>(m: &mut M, a: u64, n: usize) -> Option<[u8; 16]> {
    let mut b = [0u8; 16];
    if m.read(a, &mut b[..n]) {
        Some(b)
    } else {
        None
    }
}

fn load_operand<M: X87Mem>(cpu: &Fpu, m: &mut M, i: &Instruction, addr: u64) -> Option<F80> {
    use iced_x86::MemorySize as S;
    let mut li = false;
    Some(match i.memory_size() {
        S::Float32 => {
            let b = read_mem(m, addr, 4)?;
            Single::from_bits(u32::from_le_bytes(b[..4].try_into().unwrap()) as u128)
                .convert(&mut li)
                .value
        }
        S::Float64 => {
            let b = read_mem(m, addr, 8)?;
            Double::from_bits(u64::from_le_bytes(b[..8].try_into().unwrap()) as u128)
                .convert(&mut li)
                .value
        }
        S::Float80 => {
            let b = read_mem(m, addr, 10)?;
            F80::from_bits(u128::from_le_bytes(b))
        }
        S::Int16 => {
            let b = read_mem(m, addr, 2)?;
            F80::from_i128(i16::from_le_bytes(b[..2].try_into().unwrap()) as i128).value
        }
        S::Int32 => {
            let b = read_mem(m, addr, 4)?;
            F80::from_i128(i32::from_le_bytes(b[..4].try_into().unwrap()) as i128).value
        }
        S::Int64 => {
            let b = read_mem(m, addr, 8)?;
            F80::from_i128(i64::from_le_bytes(b[..8].try_into().unwrap()) as i128).value
        }
        _ => {
            let _ = cpu;
            return None;
        }
    })
}

/// x87 "integer indefinite" on overflow / NaN
fn to_int(v: F80, bits: usize, r: Round) -> i128 {
    if v.is_nan() {
        return -(1i128 << (bits - 1));
    }
    let mut exact = true;
    let s = v.to_i128_r(bits, r, &mut exact);
    if s.status.contains(rustc_apfloat::Status::INVALID_OP) {
        -(1i128 << (bits - 1))
    } else {
        s.value
    }
}

fn store_operand<M: X87Mem>(cpu: &Fpu, m: &mut M, i: &Instruction, addr: u64, v: F80) -> bool {
    use iced_x86::MemorySize as S;
    let mut li = false;
    match i.memory_size() {
        S::Float32 => {
            let s: Single = v.convert_r(round(cpu), &mut li).value;
            m.write(addr, &(s.to_bits() as u32).to_le_bytes())
        }
        S::Float64 => {
            let d: Double = v.convert_r(round(cpu), &mut li).value;
            m.write(addr, &(d.to_bits() as u64).to_le_bytes())
        }
        S::Float80 => m.write(addr, &v.to_bits().to_le_bytes()[..10]),
        S::Int16 | S::Int32 | S::Int64 => {
            let r = if i.mnemonic() == Mnemonic::Fisttp {
                Round::TowardZero
            } else {
                round(cpu)
            };
            let bits = i.memory_size().size() * 8;
            let n = to_int(v, bits, r);
            m.write(addr, &(n as i64).to_le_bytes()[..bits / 8])
        }
        _ => false,
    }
}

/// ZF PF CF for an x87 compare (unordered: all three)
fn cmp_flags(a: F80, b: F80) -> u64 {
    use std::cmp::Ordering::*;
    match a.partial_cmp(&b) {
        None => 0x45,
        Some(Less) => 0x01,
        Some(Equal) => 0x40,
        Some(Greater) => 0,
    }
}
/// C0 C2 C3 status-word bits for FCOM / FUCOM / FTST
fn cmp_sw(a: F80, b: F80) -> u16 {
    use std::cmp::Ordering::*;
    match a.partial_cmp(&b) {
        None => 0x4500,
        Some(Less) => 0x0100,
        Some(Equal) => 0x4000,
        Some(Greater) => 0,
    }
}

pub fn status_word(cpu: &Fpu) -> u16 {
    (cpu.x87_sw & !0x3800) | (((cpu.x87_top & 7) as u16) << 11)
}

/// Run one x87 / state instruction on `cpu`. Returns the value the semantics need (EFLAGS bits or status word);
/// Err(()) on a memory fault.
pub fn run<M: X87Mem>(
    cpu: &mut Fpu,
    m: &mut M,
    i: &Instruction,
    addr: Option<u64>,
) -> Result<u64, ()> {
    use Mnemonic as Mn;
    let a = addr.unwrap_or(0);
    let r = round(cpu);
    let mem = addr.is_some() && (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory);
    if reads(i, mem).into_iter().any(|k| is_empty(cpu, k)) {
        return underflow(cpu, m, i, if mem { addr } else { None });
    }
    let binop = |x: F80, y: F80, mn: Mnemonic, r: Round| -> F80 {
        arith(x, y, |x, y| match mn {
            Mn::Fadd | Mn::Faddp | Mn::Fiadd => x.add_r(y, r).value,
            Mn::Fsub | Mn::Fsubp | Mn::Fisub => x.sub_r(y, r).value,
            Mn::Fsubr | Mn::Fsubrp | Mn::Fisubr => y.sub_r(x, r).value,
            Mn::Fmul | Mn::Fmulp | Mn::Fimul => x.mul_r(y, r).value,
            Mn::Fdiv | Mn::Fdivp | Mn::Fidiv => x.div_r(y, r).value,
            _ => y.div_r(x, r).value,
        })
    };
    match i.mnemonic() {
        Mn::Wait | Mn::Fnclex => {
            if i.mnemonic() == Mn::Fnclex {
                cpu.x87_sw &= 0x7f00;
            }
        }
        Mn::Fninit => {
            cpu.x87_cw = 0x37f;
            cpu.x87_sw = 0;
            cpu.x87_top = 0;
            cpu.x87_tag = 0xffff;
        }
        Mn::Fld => {
            if addr.is_some() && i.memory_size() == iced_x86::MemorySize::Float80 {
                let b = read_mem(m, a, 10).ok_or(())?;
                push_raw(
                    cpu,
                    [
                        u64::from_le_bytes(b[..8].try_into().unwrap()),
                        u16::from_le_bytes([b[8], b[9]]) as u64,
                    ],
                );
            } else if addr.is_some() {
                let v = load_operand(cpu, m, i, a).ok_or(())?;
                push(cpu, v);
            } else {
                let v = raw(cpu, sti(i, 0));
                push_raw(cpu, v);
            }
        }
        Mn::Fild => {
            let v = load_operand(cpu, m, i, a).ok_or(())?;
            push(cpu, v);
        }
        Mn::Fldz => push(cpu, F80::ZERO),
        Mn::Fld1 => push(cpu, F80::from_i128(1).value),
        Mn::Fst | Mn::Fstp => {
            if addr.is_some() && i.memory_size() == iced_x86::MemorySize::Float80 {
                let v = raw(cpu, 0);
                let mut b = [0u8; 10];
                b[..8].copy_from_slice(&v[0].to_le_bytes());
                b[8..].copy_from_slice(&(v[1] as u16).to_le_bytes());
                if !m.write(a, &b) {
                    return Err(());
                }
            } else if addr.is_some() {
                let v = f80(cpu, 0);
                if !store_operand(cpu, m, i, a, v) {
                    return Err(());
                }
            } else {
                let v = raw(cpu, 0);
                set_raw(cpu, sti(i, 0), v);
            }
            if i.mnemonic() == Mn::Fstp {
                pop(cpu);
            }
        }
        Mn::Fist | Mn::Fistp | Mn::Fisttp => {
            let v = f80(cpu, 0);
            if !store_operand(cpu, m, i, a, v) {
                return Err(());
            }
            if i.mnemonic() != Mn::Fist {
                pop(cpu);
            }
        }
        Mn::Fxch => {
            let k = if i.op_count() > 1 { sti(i, 1) } else { 1 };
            let x = raw(cpu, 0);
            let y = raw(cpu, k);
            set_raw(cpu, 0, y);
            set_raw(cpu, k, x);
        }
        Mn::Fadd
        | Mn::Fsub
        | Mn::Fsubr
        | Mn::Fmul
        | Mn::Fdiv
        | Mn::Fdivr
        | Mn::Fiadd
        | Mn::Fisub
        | Mn::Fisubr
        | Mn::Fimul
        | Mn::Fidiv
        | Mn::Fidivr => {
            if addr.is_some() {
                let y = load_operand(cpu, m, i, a).ok_or(())?;
                let x = f80(cpu, 0);
                set_f80(cpu, 0, binop(x, y, i.mnemonic(), r));
            } else {
                // fop st(d), st(s)
                let d = sti(i, 0);
                let s = sti(i, 1);
                let x = f80(cpu, d);
                let y = f80(cpu, s);
                set_f80(cpu, d, binop(x, y, i.mnemonic(), r));
            }
        }
        Mn::Faddp | Mn::Fsubp | Mn::Fsubrp | Mn::Fmulp | Mn::Fdivp | Mn::Fdivrp => {
            let d = if i.op_count() > 0 { sti(i, 0) } else { 1 };
            let x = f80(cpu, d);
            let y = f80(cpu, 0);
            set_f80(cpu, d, binop(x, y, i.mnemonic(), r));
            pop(cpu);
        }
        Mn::Fchs => {
            let x = f80(cpu, 0);
            set_f80(cpu, 0, -x);
        }
        Mn::Fabs => {
            let x = f80(cpu, 0);
            set_f80(cpu, 0, x.abs());
        }
        Mn::Fsqrt => {
            let x = f80(cpu, 0);
            let v = if unsupported(x) {
                indef()
            } else if x.is_nan() {
                quiet(x)
            } else if x.is_negative() && !x.is_zero() {
                indef()
            } else if x.is_zero() || x.is_infinite() {
                x
            } else {
                sqrt80(x, r)
            };
            set_f80(cpu, 0, v);
        }
        Mn::Frndint => {
            let x = f80(cpu, 0);
            set_f80(cpu, 0, x.round_to_integral(r).value);
        }
        Mn::Fprem | Mn::Fprem1 => {
            let x = f80(cpu, 0);
            let y = f80(cpu, 1);
            let v = if i.mnemonic() == Mn::Fprem {
                x.c_fmod(y).value
            } else {
                x.ieee_rem(y).value
            };
            // quotient bits: C0 = Q2, C3 = Q1, C1 = Q0 of the (complete) quotient; C2 = 0 (the partial remainder of
            // hardware for exponent differences above 63 is not modelled: the final remainder is the same)
            let q = x
                .sub_r(v, Round::NearestTiesToEven)
                .value
                .div_r(y, Round::NearestTiesToEven)
                .value
                .round_to_integral(Round::TowardZero)
                .value;
            let qi = if q.is_finite() {
                to_int(q.abs(), 64, Round::TowardZero) as u64
            } else {
                0
            };
            set_f80(cpu, 0, v);
            let mut c = 0u16;
            if qi & 4 != 0 {
                c |= 0x0100;
            }
            if qi & 2 != 0 {
                c |= 0x4000;
            }
            if qi & 1 != 0 {
                c |= 0x0200;
            }
            cpu.x87_sw = (cpu.x87_sw & !0x4700) | c;
        }
        Mn::Fscale => {
            let x = f80(cpu, 0);
            let y = f80(cpu, 1);
            let n = to_int(y, 32, Round::TowardZero) as i32;
            set_f80(cpu, 0, x.scalbn_r(n, r));
        }
        Mn::Fucomi | Mn::Fucomip | Mn::Fcomi | Mn::Fcomip => {
            let k = sti(i, 1);
            let f = cmp_flags(f80(cpu, 0), f80(cpu, k));
            if matches!(i.mnemonic(), Mn::Fucomip | Mn::Fcomip) {
                pop(cpu);
            }
            return Ok(f);
        }
        Mn::Fucom
        | Mn::Fucomp
        | Mn::Fucompp
        | Mn::Fcom
        | Mn::Fcomp
        | Mn::Fcompp
        | Mn::Ftst
        | Mn::Ficom
        | Mn::Ficomp => {
            let y = if i.mnemonic() == Mn::Ftst {
                F80::ZERO
            } else if addr.is_some() {
                load_operand(cpu, m, i, a).ok_or(())?
            } else if i.op_count() > 1 {
                f80(cpu, sti(i, 1))
            } else {
                f80(cpu, 1)
            };
            let c = cmp_sw(f80(cpu, 0), y);
            cpu.x87_sw = (cpu.x87_sw & !0x4700) | c;
            match i.mnemonic() {
                Mn::Fucomp | Mn::Fcomp | Mn::Ficomp => pop(cpu),
                Mn::Fucompp | Mn::Fcompp => {
                    pop(cpu);
                    pop(cpu)
                }
                _ => {}
            }
        }
        Mn::Fxam => {
            let x = f80(cpu, 0);
            let p = cpu.x87_top as usize & 7;
            let empty = (cpu.x87_tag >> (2 * p)) & 3 == 3;
            let c1 = if x.is_negative() { 0x0200 } else { 0 };
            let c = if empty {
                0x4100
            } else if x.is_nan() {
                0x0100
            } else if x.is_infinite() {
                0x0500
            } else if x.is_zero() {
                0x4000
            } else if x.is_denormal() {
                0x4400
            } else {
                0x0400
            };
            cpu.x87_sw = (cpu.x87_sw & !0x4700) | c | c1;
        }
        Mn::Fnstsw => {
            let sw = status_word(cpu);
            if addr.is_some() {
                if !m.write(a, &sw.to_le_bytes()) {
                    return Err(());
                }
            }
            return Ok(sw as u64);
        }
        Mn::Fnstcw => {
            if !m.write(a, &cpu.x87_cw.to_le_bytes()) {
                return Err(());
            }
        }
        // reserved control-word bits (7, 13-15) read as 0, bit 6 as 1
        Mn::Fldcw => {
            let b = read_mem(m, a, 2).ok_or(())?;
            cpu.x87_cw = (u16::from_le_bytes([b[0], b[1]]) & 0x1f7f) | 0x40;
        }
        Mn::Ffree => {
            let p = (cpu.x87_top as usize + sti(i, 0)) & 7;
            cpu.x87_tag |= 3 << (2 * p);
        }
        Mn::Fincstp => cpu.x87_top = (cpu.x87_top + 1) & 7,
        Mn::Fdecstp => cpu.x87_top = (cpu.x87_top + 7) & 7,
        Mn::Fnstenv => {
            let small = i.memory_size() == iced_x86::MemorySize::FpuEnv14;
            let b = env_image(cpu, small);
            if !m.write(a, &b) {
                return Err(());
            }
            cpu.x87_cw |= 0x3f; // fnstenv masks all exceptions
        }
        Mn::Fldenv => {
            let small = i.memory_size() == iced_x86::MemorySize::FpuEnv14;
            let mut b = vec![0u8; if small { 14 } else { 28 }];
            if !m.read(a, &mut b) {
                return Err(());
            }
            load_env(cpu, &b, small);
        }
        Mn::Fnsave => {
            // the environment, the registers in stack order (10 bytes each), then FNINIT
            let small = i.memory_size() == iced_x86::MemorySize::FpuState94;
            let mut b = env_image(cpu, small);
            for k in 0..8 {
                let v = raw(cpu, k);
                b.extend_from_slice(&v[0].to_le_bytes());
                b.extend_from_slice(&(v[1] as u16).to_le_bytes());
            }
            if !m.write(a, &b) {
                return Err(());
            }
            cpu.x87_cw = 0x37f;
            cpu.x87_sw = 0;
            cpu.x87_top = 0;
            cpu.x87_tag = 0xffff;
        }
        Mn::Frstor => {
            let small = i.memory_size() == iced_x86::MemorySize::FpuState94;
            let n = if small { 14 } else { 28 };
            let mut b = vec![0u8; n + 80];
            if !m.read(a, &mut b) {
                return Err(());
            }
            let tag = {
                load_env(cpu, &b[..n], small);
                cpu.x87_tag
            };
            for k in 0..8 {
                let o = n + 10 * k;
                let p = (cpu.x87_top as usize + k) & 7;
                cpu.st[p] = [
                    u64::from_le_bytes(b[o..o + 8].try_into().unwrap()),
                    u16::from_le_bytes([b[o + 8], b[o + 9]]) as u64,
                ];
            }
            cpu.x87_tag = tag;
        }
        Mn::Fcmovb
        | Mn::Fcmove
        | Mn::Fcmovbe
        | Mn::Fcmovu
        | Mn::Fcmovnb
        | Mn::Fcmovne
        | Mn::Fcmovnbe
        | Mn::Fcmovnu => {
            // the condition (from the semantics) is in the address argument
            if a != 0 {
                let v = raw(cpu, sti(i, 1));
                set_raw(cpu, 0, v);
            }
        }
        Mn::Ffreep => {
            let p = (cpu.x87_top as usize + sti(i, 0)) & 7;
            cpu.x87_tag |= 3 << (2 * p);
            pop(cpu);
        }
        Mn::Fstpnce => {
            let v = raw(cpu, 0);
            set_raw(cpu, sti(i, 0), v);
            pop(cpu);
        }
        Mn::Fnop | Mn::Fndisi | Mn::Fneni | Mn::Fnsetpm => {}
        Mn::Fldl2e | Mn::Fldl2t | Mn::Fldlg2 | Mn::Fldln2 | Mn::Fldpi => {
            // the 64-bit mantissas truncated, and whether the rest is above one half (computed to 120 digits):
            // round to nearest adds one then; upward always (the rest is never zero); downward and toward zero never
            let (e, mant, above_half) = match i.mnemonic() {
                Mn::Fldpi => (0x4000u64, 0xc90f_daa2_2168_c234u64, true),
                Mn::Fldl2t => (0x4000, 0xd49a_784b_cd1b_8afe, false),
                Mn::Fldl2e => (0x3fff, 0xb8aa_3b29_5c17_f0bb, true),
                Mn::Fldlg2 => (0x3ffd, 0x9a20_9a84_fbcf_f798, true),
                _ => (0x3ffe, 0xb172_17f7_d1cf_79ab, true),
            };
            let up = match r {
                Round::NearestTiesToEven => above_half,
                Round::TowardPositive => true,
                _ => false,
            };
            push_raw(cpu, [mant + up as u64, e]);
        }
        Mn::Fbld => {
            // 18 packed BCD digits and a sign byte
            let b = read_mem(m, a, 10).ok_or(())?;
            let mut v: u128 = 0;
            for k in (0..9).rev() {
                v = v * 100 + ((b[k] >> 4) as u128) * 10 + (b[k] & 15) as u128;
            }
            let x = F80::from_u128(v).value;
            push(cpu, if b[9] & 0x80 != 0 { -x } else { x });
        }
        Mn::Fbstp => {
            let x = f80(cpu, 0);
            let rd = x.round_to_integral(r).value;
            let mut out = [0u8; 10];
            let big = F80::from_u128(999_999_999_999_999_999).value;
            if x.is_nan() || x.is_infinite() || rd.abs() > big {
                // packed BCD indefinite
                out[7] = 0xc0;
                out[8] = 0xff;
                out[9] = 0xff;
            } else {
                let mut n = to_int(rd.abs(), 64, Round::TowardZero) as u64;
                for byte in out.iter_mut().take(9) {
                    let lo = n % 10;
                    n /= 10;
                    let hi = n % 10;
                    n /= 10;
                    *byte = ((hi << 4) | lo) as u8;
                }
                if rd.is_negative() {
                    out[9] = 0x80;
                }
            }
            if !m.write(a, &out) {
                return Err(());
            }
            pop(cpu);
        }
        Mn::Fxtract => {
            // ST(0) = significand, ST(1) = exponent
            let x = f80(cpu, 0);
            if x.is_zero() {
                set_f80(cpu, 0, -F80::INFINITY);
                push(cpu, x);
            } else if x.is_infinite() {
                set_f80(cpu, 0, F80::INFINITY);
                push(cpu, x);
            } else if x.is_nan() {
                set_f80(cpu, 0, x);
                push(cpu, x);
            } else {
                let e = x.ilogb();
                let sig = x.scalbn(-e);
                set_f80(cpu, 0, F80::from_i128(e as i128).value);
                push(cpu, sig);
            }
        }
        // the transcendental instructions through f64 (53 of the 64 mantissa bits; approximations)
        Mn::F2xm1 => {
            let x = to_f64(f80(cpu, 0));
            set_f80(cpu, 0, of_f64((x * std::f64::consts::LN_2).exp_m1()));
        }
        Mn::Fyl2x | Mn::Fyl2xp1 => {
            let x = to_f64(f80(cpu, 0));
            let y = to_f64(f80(cpu, 1));
            let l = if i.mnemonic() == Mn::Fyl2x {
                x.log2()
            } else {
                x.ln_1p() / std::f64::consts::LN_2
            };
            set_f80(cpu, 1, of_f64(y * l));
            pop(cpu);
        }
        Mn::Fpatan => {
            let x = to_f64(f80(cpu, 0));
            let y = to_f64(f80(cpu, 1));
            set_f80(cpu, 1, of_f64(y.atan2(x)));
            pop(cpu);
        }
        Mn::Fsin | Mn::Fcos | Mn::Fptan | Mn::Fsincos => {
            let x80 = f80(cpu, 0);
            let lim = F80::from_u128(1u128 << 63).value;
            if x80.is_finite() && x80.abs() >= lim {
                // out of range: C2 = 1, the operand stays
                cpu.x87_sw |= 0x0400;
            } else {
                cpu.x87_sw &= !0x0400;
                let x = to_f64(x80);
                match i.mnemonic() {
                    Mn::Fsin => set_f80(cpu, 0, of_f64(x.sin())),
                    Mn::Fcos => set_f80(cpu, 0, of_f64(x.cos())),
                    Mn::Fptan => {
                        set_f80(cpu, 0, of_f64(x.tan()));
                        push(cpu, F80::from_i128(1).value);
                    }
                    _ => {
                        let (s, c) = x.sin_cos();
                        set_f80(cpu, 0, of_f64(s));
                        push(cpu, of_f64(c));
                    }
                }
            }
        }
        Mn::Ldmxcsr => {
            let b = read_mem(m, a, 4).ok_or(())?;
            cpu.mxcsr = u32::from_le_bytes(b[..4].try_into().unwrap());
        }
        Mn::Stmxcsr => {
            if !m.write(a, &cpu.mxcsr.to_le_bytes()) {
                return Err(());
            }
        }
        Mn::Fxsave | Mn::Fxsave64 => {
            let mut b = vec![0u8; 512];
            b[0..2].copy_from_slice(&cpu.x87_cw.to_le_bytes());
            b[2..4].copy_from_slice(&status_word(cpu).to_le_bytes());
            // abridged tag: 1 = valid
            let mut t = 0u8;
            for p in 0..8 {
                if (cpu.x87_tag >> (2 * p)) & 3 != 3 {
                    t |= 1 << p;
                }
            }
            b[4] = t;
            b[24..28].copy_from_slice(&cpu.mxcsr.to_le_bytes());
            b[28..32].copy_from_slice(&0xffffu32.to_le_bytes());
            for k in 0..8 {
                let p = (cpu.x87_top as usize + k) & 7;
                b[32 + 16 * k..40 + 16 * k].copy_from_slice(&cpu.st[p][0].to_le_bytes());
                b[40 + 16 * k..42 + 16 * k].copy_from_slice(&(cpu.st[p][1] as u16).to_le_bytes());
            }
            for x in 0..16 {
                b[160 + 16 * x..168 + 16 * x].copy_from_slice(&cpu.xmm[x][0].to_le_bytes());
                b[168 + 16 * x..176 + 16 * x].copy_from_slice(&cpu.xmm[x][1].to_le_bytes());
            }
            // bytes 416-511 (reserved, and available to software) are not written
            if !m.write(a, &b[..416]) {
                return Err(());
            }
        }
        Mn::Fxrstor | Mn::Fxrstor64 => {
            let mut b = vec![0u8; 512];
            if !m.read(a, &mut b) {
                return Err(());
            }
            cpu.x87_cw = u16::from_le_bytes([b[0], b[1]]);
            let sw = u16::from_le_bytes([b[2], b[3]]);
            cpu.x87_top = ((sw >> 11) & 7) as u32;
            cpu.x87_sw = sw & !0x3800;
            let t = b[4];
            cpu.x87_tag = 0;
            for p in 0..8 {
                if t & (1 << p) == 0 {
                    cpu.x87_tag |= 3 << (2 * p);
                }
            }
            cpu.mxcsr = u32::from_le_bytes(b[24..28].try_into().unwrap());
            for k in 0..8 {
                let p = (cpu.x87_top as usize + k) & 7;
                cpu.st[p][0] = u64::from_le_bytes(b[32 + 16 * k..40 + 16 * k].try_into().unwrap());
                cpu.st[p][1] =
                    u16::from_le_bytes(b[40 + 16 * k..42 + 16 * k].try_into().unwrap()) as u64;
            }
            for x in 0..16 {
                cpu.xmm[x][0] =
                    u64::from_le_bytes(b[160 + 16 * x..168 + 16 * x].try_into().unwrap());
                cpu.xmm[x][1] =
                    u64::from_le_bytes(b[168 + 16 * x..176 + 16 * x].try_into().unwrap());
            }
        }
        _ => return Err(()),
    }
    let _ = Register::ST0;
    Ok(0)
}
