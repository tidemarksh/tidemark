//! The vector and floating-point operations translated x86 code computes itself (`engine::simd`) give what the
//! runtime gives (`exec::vop_eval`, `exec::fop_eval`), bit for bit: each inlined form is run under wasmtime on values
//! that include NaNs (quiet, signalling, of either sign), infinities, zeros of both signs, denormals, the largest and
//! smallest numbers, and integers at the edges of the conversions, and on random bits.

use tm_cpu_x86_64::engine::simd::{fop_inline, vop_inline};
use tm_cpu_x86_64::exec::{fop_eval, vop_eval};
use tm_cpu_x86_64::ops::{FOp, VOp};
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction as W, Module,
    TypeSection, ValType,
};
use wasmtime::{Engine, Instance, Store, V128};

/// xorshift: the same values in every run
struct Bits(u64);
impl Bits {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const F32: &[u32] = &[
    0,
    0x8000_0000,
    0x3f80_0000,
    0xbf80_0000,
    0x7f80_0000,
    0xff80_0000,
    0x7fc0_0000,
    0xffc0_0000,
    0x7f80_0001,
    0xff80_0001,
    0x7fbf_ffff,
    0x0000_0001,
    0x8000_0001,
    0x007f_ffff,
    0x0080_0000,
    0x7f7f_ffff,
    0xff7f_ffff,
    0x4f00_0000,
    0xcf00_0000,
    0x4effffff,
    0xcf000001,
    0x5f00_0000,
    0xdf00_0000,
    0x3f00_0000,
    0x4040_0000,
];
const F64: &[u64] = &[
    0,
    0x8000_0000_0000_0000,
    0x3ff0_0000_0000_0000,
    0xbff0_0000_0000_0000,
    0x7ff0_0000_0000_0000,
    0xfff0_0000_0000_0000,
    0x7ff8_0000_0000_0000,
    0xfff8_0000_0000_0000,
    0x7ff0_0000_0000_0001,
    0xfff0_0000_0000_0001,
    0x0000_0000_0000_0001,
    0x000f_ffff_ffff_ffff,
    0x0010_0000_0000_0000,
    0x7fef_ffff_ffff_ffff,
    0x41e0_0000_0000_0000,
    0xc1e0_0000_0000_0000,
    0xc1e0_0000_0020_0000,
    0x41df_ffff_ffc0_0000,
    0x43e0_0000_0000_0000,
    0xc3e0_0000_0000_0000,
    0x43df_ffff_ffff_ffff,
    0x3fe0_0000_0000_0000,
    0x4004_0000_0000_0000,
];
const I16: &[u16] = &[
    0, 1, 0x7fff, 0x8000, 0xffff, 0x8001, 0x00ff, 0xff00, 0x0080, 0x007f,
];

/// A 64-bit value: special floats of either width, special 16-bit integers, or random bits.
fn word(r: &mut Bits) -> u64 {
    match r.next() % 5 {
        0 => {
            let lo = F32[(r.next() % F32.len() as u64) as usize] as u64;
            let hi = F32[(r.next() % F32.len() as u64) as usize] as u64;
            lo | hi << 32
        }
        1 => F64[(r.next() % F64.len() as u64) as usize],
        2 => (0..4).fold(0, |w, k| {
            w | (I16[(r.next() % I16.len() as u64) as usize] as u64) << (16 * k)
        }),
        _ => r.next(),
    }
}

/// A module of one function `f` of `params` -> `result` whose body is `body`.
fn module(params: &[ValType], result: ValType, body: &[W<'static>]) -> Vec<u8> {
    let mut m = Module::new();
    let mut types = TypeSection::new();
    types.ty().function(params.to_vec(), [result]);
    m.section(&types);
    let mut fns = FunctionSection::new();
    fns.function(0);
    m.section(&fns);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    m.section(&exports);
    let mut code = CodeSection::new();
    let mut f = Function::new([]);
    for i in body {
        f.instruction(i);
    }
    f.instruction(&W::End);
    code.function(&f);
    m.section(&code);
    m.finish()
}

fn vops() -> Vec<VOp> {
    use VOp::*;
    let mut all = vec![
        SubSatU8,
        SubSatU16,
        AddSatU8,
        AddSatU16,
        AddSatS8,
        AddSatS16,
        SubSatS8,
        SubSatS16,
        MulLo16,
        MulLo32,
        MulU32x2,
        MinS16,
        MaxS16,
        MulHiS16,
        MulHiU16,
        MAddWd,
        SadBw,
        AvgU8,
        AvgU16,
        PackSs16To8,
        PackUs16To8,
        PackSs32To16,
        AddF32,
        SubF32,
        MulF32,
        DivF32,
        AddF64,
        SubF64,
        MulF64,
        DivF64,
        MinF32,
        MaxF32,
        MinF64,
        MaxF64,
        SqrtF32,
        SqrtF64,
    ];
    all.extend((0..16).map(CmpF32));
    all.extend((0..16).map(CmpF64));
    // x86-64-v2's
    all.extend([
        MinS8,
        MaxS8,
        MinU16,
        MaxU16,
        MinS32,
        MaxS32,
        MinU32,
        MaxU32,
        Eq64,
        Gt64S,
        PackUs32To16,
        Abs8,
        Abs16,
        Abs32,
        Shufb,
        MulS32x2,
        MulHrsW,
        Sign8,
        Sign16,
        Sign32,
        MAddUbSw,
        HAdd16,
        HAddSat16,
        HSub16,
        HSubSat16,
        HAdd32,
        HSub32,
    ]);
    all.extend([0, 1, 5, 15, 16, 17, 31, 32, 255].map(Align));
    all.extend([0, 1, 0x5a, 0xa5, 0xff].map(Blend16));
    all.extend([0, 1, 5, 10, 15].map(Blend32));
    all.extend([0, 1, 2, 3].map(Blend64));
    for (from, to) in [(1, 2), (1, 4), (1, 8), (2, 4), (2, 8), (4, 8)] {
        for signed in [false, true] {
            all.push(Extend { from, to, signed });
        }
    }
    for m in [0, 1, 2, 3, 4, 8, 9, 10, 11, 12] {
        all.extend([RoundF32(m), RoundF64(m)]);
    }
    all
}

fn fops() -> Vec<FOp> {
    use FOp::*;
    vec![
        AddF64,
        SubF64,
        MulF64,
        DivF64,
        MinF64,
        MaxF64,
        SqrtF64,
        AddF32,
        SubF32,
        MulF32,
        DivF32,
        MinF32,
        MaxF32,
        SqrtF32,
        I64ToF64,
        I32ToF64,
        I64ToF32,
        I32ToF32,
        F32ToF64,
        F64ToF32,
        F64ToI64Trunc,
        F64ToI32Trunc,
        F32ToI64Trunc,
        F32ToI32Trunc,
        F64ToI64Round,
        F64ToI32Round,
        CmpFlagsF64,
        CmpFlagsF32,
        CmpPredF64,
        CmpPredF32,
    ]
}

#[test]
fn inlined_vector_operations_give_what_the_runtime_gives() {
    let engine = Engine::default();
    let mut r = Bits(0x9e37_79b9_7f4a_7c15);
    for op in vops() {
        let mut body = Vec::new();
        assert!(vop_inline(op, 0, 1, &mut body), "{op:?} is not inlined");
        let wasm = module(&[ValType::V128, ValType::V128], ValType::V128, &body);
        let m = wasmtime::Module::new(&engine, &wasm).unwrap_or_else(|e| panic!("{op:?}: {e}"));
        let mut store = Store::new(&engine, ());
        let i = Instance::new(&mut store, &m, &[]).unwrap();
        let f = i
            .get_typed_func::<(V128, V128), V128>(&mut store, "f")
            .unwrap();
        for _ in 0..20_000 {
            let (a, b) = ([word(&mut r), word(&mut r)], [word(&mut r), word(&mut r)]);
            let v = |x: [u64; 2]| V128::from(x[0] as u128 | (x[1] as u128) << 64);
            let got = f.call(&mut store, (v(a), v(b))).unwrap().as_u128();
            let want = vop_eval(op, a, b);
            let want = want[0] as u128 | (want[1] as u128) << 64;
            assert_eq!(
                got, want,
                "{op:?} of {a:x?} and {b:x?}: {got:032x}, the runtime {want:032x}"
            );
        }
    }
}

#[test]
fn inlined_scalar_operations_give_what_the_runtime_gives() {
    let engine = Engine::default();
    let mut r = Bits(0x2545_f491_4f6c_dd1d);
    for op in fops() {
        let mut body = Vec::new();
        assert!(fop_inline(op, 0, 1, &mut body), "{op:?} is not inlined");
        let wasm = module(&[ValType::I64, ValType::I64], ValType::I64, &body);
        let m = wasmtime::Module::new(&engine, &wasm).unwrap_or_else(|e| panic!("{op:?}: {e}"));
        let mut store = Store::new(&engine, ());
        let i = Instance::new(&mut store, &m, &[]).unwrap();
        let f = i
            .get_typed_func::<(i64, i64), i64>(&mut store, "f")
            .unwrap();
        for _ in 0..20_000 {
            let (a, b) = (word(&mut r), word(&mut r));
            let got = f.call(&mut store, (a as i64, b as i64)).unwrap() as u64;
            let want = fop_eval(op, a, b);
            assert_eq!(
                got, want,
                "{op:?} of {a:x} and {b:x}: {got:x}, the runtime {want:x}"
            );
        }
    }
}

/// FNV-1a of the bytes.
fn fnv_bytes(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The code's bytes as wasm encodes it.
fn encoded(code: &[W<'static>]) -> Vec<u8> {
    use wasm_encoder::Encode;
    let mut b = Vec::new();
    for w in code {
        w.encode(&mut b);
    }
    b
}

/// The code every inline form makes is as pinned (a change of the shared SIMD part must not change x86-64's code).
#[test]
fn inline_forms_are_unchanged() {
    let mut all = Vec::new();
    for op in vops() {
        let mut out = Vec::new();
        let ok = vop_inline(op, 3, 4, &mut out);
        all.push(ok as u8);
        all.extend(encoded(&out));
    }
    for op in fops() {
        let mut out = Vec::new();
        let ok = fop_inline(op, 3, 4, &mut out);
        all.push(ok as u8);
        all.extend(encoded(&out));
    }
    let h = fnv_bytes(&all);
    eprintln!("x86-64 inline forms: {} bytes, {h:#018x}", all.len());
    assert_eq!(
        h, PINNED,
        "x86-64's inline SIMD and floating-point code changed"
    );
}
const PINNED: u64 = 0x7ba9_59b5_3fb9_6ea8;
