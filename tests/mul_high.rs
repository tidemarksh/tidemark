//! The high half of a 64 x 64 product that translated code computes itself (`tm_engine::wasm::mul_high`, x86's MUL and
//! IMUL, RISC-V's MULHU, MULH and MULHSU) is the high half of the 128-bit product, and its carry-less products
//! (`tm_engine::wasm::carryless`, RISC-V's CLMUL, CLMULH, CLMULR) are those of the 128-bit carry-less product: under
//! wasmtime, on edge values and random ones.

use tm_engine::wasm::{Carryless, Sink, carryless, mul_high};
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction as W, Module,
    TypeSection, ValType,
};
use wasmtime::{Engine, Instance, Store};

/// A function's body, encoded.
struct Body(Vec<u8>);
impl Sink for Body {
    fn e(&mut self, i: W) {
        use wasm_encoder::Encode;
        i.encode(&mut self.0);
    }
    fn at(&self) -> u32 {
        0
    }
    fn hint(&mut self, _: u32) {}
}

/// `f(a, b) -> (unsigned, signed, signed by unsigned)`: params 0, 1; temporaries 2, 3.
fn module() -> Vec<u8> {
    module_of(|body| {
        mul_high(body, 0, 1, [2, 3], &[]);
        mul_high(body, 0, 1, [2, 3], &[(0, 1), (1, 0)]);
        mul_high(body, 0, 1, [2, 3], &[(0, 1)]);
    })
}

/// `f(a, b) -> (low, high, reversed)` carry-less parts.
fn module_carryless() -> Vec<u8> {
    module_of(|body| {
        for part in [Carryless::Low, Carryless::High, Carryless::Reversed] {
            carryless(body, 0, 1, [2, 3], part);
        }
    })
}

/// A module whose `f(i64, i64) -> (i64, i64, i64)` is the code `code` writes.
fn module_of(code: impl FnOnce(&mut Body)) -> Vec<u8> {
    let mut types = TypeSection::new();
    types
        .ty()
        .function([ValType::I64, ValType::I64], [ValType::I64; 3]);
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    let mut body = Body(Vec::new());
    code(&mut body);
    let mut f = Function::new([(2, ValType::I64)]);
    f.raw(body.0);
    f.instruction(&W::End);
    let mut c = CodeSection::new();
    c.function(&f);
    let mut m = Module::new();
    m.section(&types)
        .section(&functions)
        .section(&exports)
        .section(&c);
    m.finish()
}

#[test]
fn the_high_half_is_the_128_bit_products() {
    let engine = Engine::default();
    let mut store = Store::new(&engine, ());
    let m = wasmtime::Module::new(&engine, module()).unwrap();
    let inst = Instance::new(&mut store, &m, &[]).unwrap();
    let f = inst
        .get_typed_func::<(i64, i64), (i64, i64, i64)>(&mut store, "f")
        .unwrap();
    let edges = [
        0u64,
        1,
        2,
        0xffff_ffff,
        0x1_0000_0000,
        i64::MAX as u64,
        i64::MIN as u64,
        u64::MAX,
        0xdead_beef_cafe_f00d,
    ];
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut pairs: Vec<(u64, u64)> = edges
        .iter()
        .flat_map(|&a| edges.iter().map(move |&b| (a, b)))
        .collect();
    pairs.extend((0..100_000).map(|_| (next(), next())));
    for (a, b) in pairs {
        let (u, s, su) = f.call(&mut store, (a as i64, b as i64)).unwrap();
        let want_u = ((a as u128 * b as u128) >> 64) as u64;
        let want_s = ((a as i64 as i128 * b as i64 as i128) >> 64) as u64;
        let want_su = ((a as i64 as i128 * b as u128 as i128) >> 64) as u64;
        assert_eq!(
            (u as u64, s as u64, su as u64),
            (want_u, want_s, want_su),
            "{a:#x} * {b:#x}"
        );
    }
}

/// The carry-less product of `a` and `b`, all 128 bits.
fn clmul(a: u64, b: u64) -> u128 {
    (0..64)
        .filter(|k| b >> k & 1 != 0)
        .fold(0u128, |r, k| r ^ (a as u128) << k)
}

#[test]
fn the_carryless_parts_are_the_128_bit_products() {
    let engine = Engine::default();
    let mut store = Store::new(&engine, ());
    let m = wasmtime::Module::new(&engine, module_carryless()).unwrap();
    let inst = Instance::new(&mut store, &m, &[]).unwrap();
    let f = inst
        .get_typed_func::<(i64, i64), (i64, i64, i64)>(&mut store, "f")
        .unwrap();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let edges = [0u64, 1, 2, 1 << 63, u64::MAX, 0xdead_beef_cafe_f00d];
    let mut pairs: Vec<(u64, u64)> = edges
        .iter()
        .flat_map(|&a| edges.iter().map(move |&b| (a, b)))
        .collect();
    pairs.extend((0..20_000).map(|_| (next(), next())));
    for (a, b) in pairs {
        let (lo, hi, rev) = f.call(&mut store, (a as i64, b as i64)).unwrap();
        let p = clmul(a, b);
        assert_eq!(
            (lo as u64, hi as u64, rev as u64),
            (p as u64, (p >> 64) as u64, (p >> 63) as u64),
            "{a:#x} clmul {b:#x}"
        );
    }
}
