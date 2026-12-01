//! The scalar floating-point arithmetic translated AArch64 code computes itself (`engine::fpa`) gives what the
//! reference gives (`fp::exec`), bit for bit, the FPSR flags too: every form is run under wasmtime on special values
//! (zeros, infinities, NaNs, denormals, the smallest and largest normals, integers at the edges of conversions) and
//! random ones, with FPCR at its defaults. Where the inline form says its result holds, its result and flags must be
//! the reference's; where it says not, the reference runs the instruction (nothing to compare). Most must hold.

use tm_cpu_aarch64::arch::ArchState;
use tm_cpu_aarch64::engine::fpa::{self, Bin, Locals};
use tm_cpu_aarch64::mem::{FlatMem, NoPlatform};
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction as W, Module,
    TypeSection, ValType,
};
use wasmtime::{Engine, Instance, Store};

struct Bits(u64);
impl Bits {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const F64S: &[u64] = &[
    0,
    0x8000_0000_0000_0000,
    0x3ff0_0000_0000_0000,
    0xbff0_0000_0000_0000,
    0x7ff0_0000_0000_0000,
    0xfff0_0000_0000_0000,
    0x7ff8_0000_0000_0000,
    0x7ff0_0000_0000_0001,
    0x0000_0000_0000_0001,
    0x000f_ffff_ffff_ffff,
    0x0010_0000_0000_0000,
    0x7fef_ffff_ffff_ffff,
    0x4000_0000_0000_0000,
    0x3fe0_0000_0000_0000,
    0x43e0_0000_0000_0000,
    0xc3e0_0000_0000_0000,
    0x41e0_0000_0000_0000,
    0x41f0_0000_0000_0000,
    0x4024_0000_0000_0000,
    0x3fb9_9999_9999_999a,
    0x4008_0000_0000_0000,
];
const F32S: &[u32] = &[
    0, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x7f80_0001, 1, 0x007f_ffff,
    0x0080_0000, 0x7f7f_ffff, 0x4000_0000, 0x3f00_0000, 0x5f00_0000, 0xdf00_0000, 0x4f00_0000, 0x4f80_0000,
    0x4120_0000, 0x3dcc_cccd, 0x4040_0000,
];

fn value(bits: &mut Bits, double: bool) -> u64 {
    match bits.next() % 4 {
        0 if double => F64S[(bits.next() % F64S.len() as u64) as usize],
        0 => F32S[(bits.next() % F32S.len() as u64) as usize] as u64,
        // (ordinary numbers: random sign and fraction, an exponent near 0)
        1 if double => (bits.next() & 0x800f_ffff_ffff_ffff) | (0x3c0 + bits.next() % 0x80) << 52,
        1 => (bits.next() as u32 & 0x807f_ffff | ((0x60 + bits.next() % 0x40) as u32) << 23) as u64,
        2 if double => bits.next(),
        2 => bits.next() as u32 as u64,
        // small integers
        _ if double => (((bits.next() % 2001) as i64 - 1000) as f64).to_bits(),
        _ => (((bits.next() % 2001) as i64 - 1000) as f32).to_bits() as u64,
    }
}

/// The module: `f(a: i64, b: i64, c: i64) -> (i64 result, i32 flags, i32 ok)` running `code` on locals 0, 1, 2.
fn module(code: &[W<'static>]) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function(
        [ValType::I64, ValType::I64, ValType::I64],
        [ValType::I64, ValType::I32, ValType::I32],
    );
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    // locals: 3 r (i64), 4 flags, 5 ok (i32), 6..14 f64
    let mut f = Function::new([(1, ValType::I64), (2, ValType::I32), (8, ValType::F64)]);
    for w in code {
        f.instruction(w);
    }
    f.instruction(&W::LocalGet(3));
    f.instruction(&W::LocalGet(4));
    f.instruction(&W::LocalGet(5));
    f.instruction(&W::End);
    let mut c = CodeSection::new();
    c.function(&f);
    let mut m = Module::new();
    m.section(&types).section(&functions).section(&exports).section(&c);
    m.finish()
}

const L: Locals = Locals {
    f: [6, 7, 8, 9, 10, 11, 12, 13],
    r: 3,
    flags: 4,
    ok: 5,
    rules: fpa::RULES,
};

/// What the reference makes of instruction `i` with V1 = a, V2 = b, X1 = a (for the conversions from integers):
/// (V0's low 64 bits, or X0, or NZCV; FPSR).
fn reference(i: u32, a: u64, b: u64, c: u64, into_x: bool, nzcv: bool) -> Option<(u64, u32)> {
    let mut st = ArchState::default();
    st.sys.cpacr_el1 = 3 << 20;
    st.v[1] = a as u128;
    st.v[2] = b as u128;
    st.v[3] = c as u128;
    st.x[1] = a;
    let mut mem = FlatMem {
        base: 0,
        bytes: vec![0; 16],
        platform: NoPlatform,
    };
    match tm_cpu_aarch64::fp::exec(&mut st, &mut mem, i) {
        tm_cpu_aarch64::sys::Sys::Next => {}
        _ => return None,
    }
    let r = if nzcv {
        st.pstate.nzcv as u64
    } else if into_x {
        st.x[0]
    } else {
        st.v[0] as u64
    };
    Some((r, st.fpsr))
}

#[test]
fn inline_floating_point_gives_what_the_reference_gives() {
    let engine = Engine::default();
    let mut bits = Bits(0x2545_f491_4f6c_dd1d);
    // (name, instruction with Rd 0, Rn 1, Rm 2, the inline code, double, the result in X0, NZCV)
    let mut forms: Vec<(String, u32, Vec<W<'static>>, bool, bool, bool)> = Vec::new();
    for double in [false, true] {
        let ty = if double { 1u32 << 22 } else { 0 };
        for (op, opc, name) in [
            (Bin::Mul, 0, "fmul"),
            (Bin::Div, 1, "fdiv"),
            (Bin::Add, 2, "fadd"),
            (Bin::Sub, 3, "fsub"),
            (Bin::Max, 4, "fmax"),
            (Bin::Min, 5, "fmin"),
            (Bin::MaxNm, 6, "fmaxnm"),
            (Bin::MinNm, 7, "fminnm"),
            (Bin::Nmul, 8, "fnmul"),
        ] {
            let i = 0x1e20_0800 | ty | 2 << 16 | opc << 12 | 1 << 5;
            forms.push((format!("{name} {double}"), i, fpa::binary(op, double, 0, 1, L), double, false, false));
        }
        forms.push((format!("fsqrt {double}"), 0x1e21_c000 | ty | 1 << 5, fpa::sqrt(double, 0, L), double, false, false));
        forms.push((format!("fcmp {double}"), 0x1e20_2000 | ty | 2 << 16 | 1 << 5, fpa::compare(double, 0, 1, false, L), double, false, true));
        forms.push((format!("fcmp0 {double}"), 0x1e20_2008 | ty | 1 << 5, fpa::compare(double, 0, 1, true, L), double, false, true));
        for wide in [false, true] {
            let sf = if wide { 1u32 << 31 } else { 0 };
            for signed in [true, false] {
                let o = if signed { 0 } else { 1 << 16 };
                forms.push((
                    format!("cvtf {double} {wide} {signed}"),
                    0x1e22_0000 | sf | ty | o | 1 << 5,
                    fpa::from_int(double, wide, signed, 0, L),
                    double,
                    false,
                    false,
                ));
                forms.push((
                    format!("fcvtz {double} {wide} {signed}"),
                    0x1e38_0000 | sf | ty | o | 1 << 5,
                    fpa::to_int(double, wide, signed, 0, L),
                    double,
                    true,
                    false,
                ));
            }
        }
    }
    for double in [false, true] {
        let ty = if double { 1u32 << 22 } else { 0 };
        let sz = if double { 1u32 << 22 } else { 0 };
        for (mode, exact, op, name) in [
            (fpa::Round::Nearest, false, 0b001000u32, "frintn"),
            (fpa::Round::Up, false, 0b001001, "frintp"),
            (fpa::Round::Down, false, 0b001010, "frintm"),
            (fpa::Round::Zero, false, 0b001011, "frintz"),
            (fpa::Round::Away, false, 0b001100, "frinta"),
            (fpa::Round::Nearest, true, 0b001110, "frintx"),
            (fpa::Round::Nearest, false, 0b001111, "frinti"),
        ] {
            let i = 0x1e20_4000 | ty | op << 15 | 1 << 5;
            forms.push((format!("{name} {double}"), i, fpa::round(double, mode, exact, 0, L), double, false, false));
        }
        for (o1, o0, name) in [(0u32, 0u32, "fmadd"), (0, 1, "fmsub"), (1, 0, "fnmadd"), (1, 1, "fnmsub")] {
            let i = 0x1f00_0000 | ty | o1 << 21 | 2 << 16 | o0 << 15 | 3 << 10 | 1 << 5;
            forms.push((
                format!("{name} {double}"),
                i,
                fpa::mul_add(double, o1 != o0, o1 != 0, 0, 1, 2, L),
                double,
                false,
                false,
            ));
        }
        for signed in [true, false] {
            let u = if signed { 0 } else { 1u32 << 29 };
            forms.push((
                format!("vcvtf {double} {signed}"),
                0x5e21_d800 | u | sz | 1 << 5,
                fpa::from_int(double, double, signed, 0, L),
                double,
                false,
                false,
            ));
            forms.push((
                format!("vfcvtz {double} {signed}"),
                0x5ea1_b800 | u | sz | 1 << 5,
                fpa::to_int(double, double, signed, 0, L),
                double,
                false,
                false,
            ));
        }
    }
    forms.push(("fcvt s->d".into(), 0x1e22_c000 | 1 << 5, fpa::convert(true, 0, L), false, false, false));
    forms.push(("fcvt d->s".into(), 0x1e62_4000 | 1 << 5, fpa::convert(false, 0, L), true, false, false));
    for (name, i, code, double, into_x, nzcv) in forms {
        let wasm = module(&code);
        let mut store = Store::new(&engine, ());
        let m = wasmtime::Module::new(&engine, &wasm).unwrap_or_else(|e| panic!("{name}: {e}"));
        let inst = Instance::new(&mut store, &m, &[]).unwrap();
        let f = inst
            .get_typed_func::<(i64, i64, i64), (i64, i32, i32)>(&mut store, "f")
            .unwrap();
        let (mut held, mut runs) = (0, 0);
        for _ in 0..20_000 {
            let int_operand = name.starts_with("cvtf") || name.starts_with("vcvtf");
            let a = if int_operand { bits.next() >> (bits.next() % 64) } else { value(&mut bits, double) };
            let a = if name == "fcvt s->d" { value(&mut bits, false) } else { a };
            let b = value(&mut bits, double);
            let c = value(&mut bits, double);
            let (r, flags, ok) = f.call(&mut store, (a as i64, b as i64, c as i64)).unwrap();
            runs += 1;
            if ok == 0 {
                continue;
            }
            held += 1;
            let Some((want, fpsr)) = reference(i, a, b, c, into_x, nzcv) else {
                panic!("{name}: the reference does not run {i:#010x}");
            };
            assert_eq!(
                (r as u64, flags as u32),
                (want, fpsr),
                "{name} ({i:#010x}) of {a:#x}, {b:#x}: inline {:#x} flags {flags:#x}, reference {want:#x} flags {fpsr:#x}",
                r as u64
            );
        }
        eprintln!("{name}: {held} of {runs} held");
        // (a double-precision fused product of random values is rarely exact: the reference takes most of those)
        let least = if name.starts_with("fm") || name.starts_with("fnm") { 8 } else { 3 };
        assert!(held * least > runs, "{name}: only {held} of {runs} held");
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

/// The code of every inline floating-point form is as pinned.
#[test]
fn inline_forms_are_unchanged() {
    let mut all = Vec::new();
    for double in [false, true] {
        for op in [Bin::Add, Bin::Sub, Bin::Mul, Bin::Nmul, Bin::Div, Bin::Max, Bin::Min, Bin::MaxNm, Bin::MinNm] {
            all.extend(encoded(&fpa::binary(op, double, 0, 1, L)));
        }
        all.extend(encoded(&fpa::sqrt(double, 0, L)));
        for zero in [false, true] {
            all.extend(encoded(&fpa::compare(double, 0, 1, zero, L)));
        }
        for wide in [false, true] {
            for signed in [false, true] {
                all.extend(encoded(&fpa::from_int(double, wide, signed, 0, L)));
                all.extend(encoded(&fpa::to_int(double, wide, signed, 0, L)));
            }
        }
        for mode in [fpa::Round::Nearest, fpa::Round::Up, fpa::Round::Down, fpa::Round::Zero, fpa::Round::Away] {
            for exact in [false, true] {
                all.extend(encoded(&fpa::round(double, mode, exact, 0, L)));
            }
        }
        for (n, a) in [(false, false), (true, false), (false, true), (true, true)] {
            all.extend(encoded(&fpa::mul_add(double, n, a, 0, 1, 2, L)));
        }
    }
    for to_double in [false, true] {
        all.extend(encoded(&fpa::convert(to_double, 0, L)));
    }
    let h = fnv_bytes(&all);
    eprintln!("aarch64 inline floating-point forms: {} bytes, {h:#018x}", all.len());
    assert_eq!(h, PINNED, "AArch64's inline floating-point code changed");
}
const PINNED: u64 = 0x7151_56ac_1ec7_d5a0;
