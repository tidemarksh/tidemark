//! The scalar floating-point arithmetic translated RISC-V code computes itself (`tm_engine::fpa` with fflags and
//! tininess after rounding, as `tm_cpu_riscv64::engine::lower` uses it) gives what the reference gives (`fp::exec`),
//! bit for bit, the flags too: every form is run under wasmtime on special values (zeros, infinities, NaNs,
//! subnormals, the smallest and largest normals, integers at the edges of conversions) and random ones, rounding to
//! nearest (a conversion to an integer: towards zero). Where the form says its result holds, its result and flags must
//! be the reference's; where it says not, the reference runs the instruction (nothing to compare). Most must hold.

use tm_cpu_riscv64::arch::{ArchState, sstatus};
use tm_cpu_riscv64::mem::{FlatMem, NoPlatform};
use tm_engine::fpa::{self, Bin, Locals, Rules};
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
    // (just below the smallest normal single, as doubles: products and sums that round to it)
    0x380f_ffff_f000_0000,
    0x3810_0000_0000_0000,
];
const F32S: &[u32] = &[
    0,
    0x8000_0000,
    0x3f80_0000,
    0xbf80_0000,
    0x7f80_0000,
    0xff80_0000,
    0x7fc0_0000,
    0x7f80_0001,
    1,
    0x007f_ffff,
    0x0080_0000,
    0x7f7f_ffff,
    0x4000_0000,
    0x3f00_0000,
    0x5f00_0000,
    0xdf00_0000,
    0x4f00_0000,
    0x4f80_0000,
    0x4120_0000,
    0x3dcc_cccd,
    0x4040_0000,
    0x1fff_ffff,
    0x2000_0000,
    0x1f80_0001,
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

const RULES: Rules = Rules {
    inexact: 1,
    underflow: 2,
    tiny_after_rounding: true,
};

const L: Locals = Locals {
    f: [6, 7, 8, 9, 10, 11, 12, 13],
    r: 3,
    flags: 4,
    ok: 5,
    rules: RULES,
};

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
    m.section(&types)
        .section(&functions)
        .section(&exports)
        .section(&c);
    m.finish()
}

/// A single's bits as a register holds them.
fn boxed(v: u64, double: bool) -> u64 {
    if double { v } else { v | 0xffff_ffff_0000_0000 }
}

/// What the reference makes of instruction `i` (rd 10, rs1 1, rs2 2, rs3 3) with f1 = a, f2 = b, f3 = c (of double
/// precision or NaN-boxed singles, as `in_double`), x1 = a: (x10, or f10's value of `double` precision, unboxed;
/// the flags).
fn reference(
    i: u32,
    [a, b, c]: [u64; 3],
    in_double: bool,
    into_x: bool,
    double: bool,
) -> Option<(u64, u32)> {
    let mut st = ArchState::default();
    st.csr.sstatus = sstatus::FS;
    st.f[1] = boxed(a, in_double);
    st.f[2] = boxed(b, in_double);
    st.f[3] = boxed(c, in_double);
    st.x[1] = a;
    let mut mem = FlatMem {
        base: 0,
        bytes: vec![0; 16],
        platform: NoPlatform,
    };
    match tm_cpu_riscv64::fp::exec(&mut st, &mut mem, i) {
        tm_cpu_riscv64::sys::Sys::Next => {}
        _ => return None,
    }
    let r = if into_x {
        st.x[10]
    } else if double {
        st.f[10]
    } else {
        assert_eq!(
            st.f[10] >> 32,
            0xffff_ffff,
            "{i:#010x}: a single's result is NaN-boxed"
        );
        st.f[10] & 0xffff_ffff
    };
    Some((r, st.fcsr & 0x1f))
}

/// OP-FP with funct5 `f5`, format `fmt`, rs2 field `rs2`, rounding mode `rm`.
fn op_fp(f5: u32, fmt: u32, rs2: u32, rm: u32) -> u32 {
    f5 << 27 | fmt << 25 | rs2 << 20 | 1 << 15 | rm << 12 | 10 << 7 | 0x53
}

#[test]
fn inline_floating_point_gives_what_the_reference_gives() {
    let engine = Engine::default();
    let mut bits = Bits(0x2545_f491_4f6c_dd1d);
    // (name, instruction, the inline code, the operands' precision, the result in x10, a 32-bit integer result)
    let mut forms: Vec<(String, u32, Vec<W<'static>>, bool, bool, bool)> = Vec::new();
    for double in [false, true] {
        let fmt = double as u32;
        for (op, f5, name) in [
            (Bin::Add, 0, "fadd"),
            (Bin::Sub, 1, "fsub"),
            (Bin::Mul, 2, "fmul"),
            (Bin::Div, 3, "fdiv"),
        ] {
            forms.push((
                format!("{name} {double}"),
                op_fp(f5, fmt, 2, 0),
                fpa::binary(op, double, 0, 1, L),
                double,
                false,
                false,
            ));
        }
        for (op, rm, name) in [(Bin::MinNm, 0, "fmin"), (Bin::MaxNm, 1, "fmax")] {
            forms.push((
                format!("{name} {double}"),
                op_fp(0b00101, fmt, 2, rm),
                fpa::binary(op, double, 0, 1, L),
                double,
                false,
                false,
            ));
        }
        forms.push((
            format!("fsqrt {double}"),
            op_fp(0b01011, fmt, 0, 0),
            fpa::sqrt(double, 0, L),
            double,
            false,
            false,
        ));
        for (op, name) in [
            (0x43u32, "fmadd"),
            (0x47, "fmsub"),
            (0x4b, "fnmsub"),
            (0x4f, "fnmadd"),
        ] {
            let i = 3 << 27 | fmt << 25 | 2 << 20 | 1 << 15 | 10 << 7 | op;
            forms.push((
                format!("{name} {double}"),
                i,
                fpa::mul_add(double, op & 8 != 0, op & 4 != 0, 0, 1, 2, L),
                double,
                false,
                false,
            ));
        }
        for rs2 in 0..4u32 {
            let (wide, signed) = (rs2 >= 2, rs2 & 1 == 0);
            forms.push((
                format!("fcvt.x {double} {rs2}"),
                op_fp(0b11000, fmt, rs2, 1),
                fpa::to_int(double, wide, signed, 0, L),
                double,
                true,
                !wide,
            ));
            forms.push((
                format!("fcvt.from {double} {rs2}"),
                op_fp(0b11010, fmt, rs2, 0),
                fpa::from_int(double, wide, signed, 0, L),
                double,
                false,
                false,
            ));
        }
    }
    forms.push((
        "fcvt.d.s".into(),
        op_fp(0b01000, 1, 0, 0),
        fpa::convert(true, 0, L),
        false,
        false,
        false,
    ));
    forms.push((
        "fcvt.s.d".into(),
        op_fp(0b01000, 0, 1, 0),
        fpa::convert(false, 0, L),
        true,
        false,
        false,
    ));
    for (name, i, code, double, into_x, w32) in forms {
        let wasm = module(&code);
        let mut store = Store::new(&engine, ());
        let m = wasmtime::Module::new(&engine, &wasm).unwrap_or_else(|e| panic!("{name}: {e}"));
        let inst = Instance::new(&mut store, &m, &[]).unwrap();
        let f = inst
            .get_typed_func::<(i64, i64, i64), (i64, i32, i32)>(&mut store, "f")
            .unwrap();
        let (mut held, mut runs) = (0, 0);
        // (the result's precision: a conversion's destination)
        let out_double = match name.as_str() {
            "fcvt.d.s" => true,
            "fcvt.s.d" => false,
            _ => double,
        };
        for _ in 0..20_000 {
            let a = if name.starts_with("fcvt.from") {
                bits.next() >> (bits.next() % 64)
            } else {
                value(&mut bits, double)
            };
            let b = value(&mut bits, double);
            let c = value(&mut bits, double);
            let (r, flags, ok) = f.call(&mut store, (a as i64, b as i64, c as i64)).unwrap();
            runs += 1;
            if ok == 0 {
                continue;
            }
            held += 1;
            // (as the emitter writes it: a 32-bit integer sign-extended)
            let r = if w32 { r as i32 as i64 } else { r };
            let Some((want, fflags)) = reference(i, [a, b, c], double, into_x, out_double) else {
                panic!("{name}: the reference does not run {i:#010x}");
            };
            assert_eq!(
                (r as u64, flags as u32),
                (want, fflags),
                "{name} ({i:#010x}) of {a:#x}, {b:#x}, {c:#x}: inline {:#x} flags {flags:#x}, reference {want:#x} flags \
                 {fflags:#x}",
                r as u64
            );
        }
        eprintln!("{name}: {held} of {runs} held");
        // (a double-precision fused product of random values is rarely exact: the reference takes most of those)
        let least = if name.contains("fma") || name.contains("fms") || name.contains("fnm") {
            8
        } else {
            3
        };
        assert!(held * least > runs, "{name}: only {held} of {runs} held");
    }
}
