//! NIR's ALU operations as WGSL expressions over `u32` values, bit-cast to `f32` or `i32` where the operation wants.

extern crate alloc;

use alloc::format;
use alloc::string::String;

use tm_mesa_sys::*;

use super::emit::{Emitter, SWIZZLE, name, vec};
use super::nir;

fn f(e: &str, n: u32) -> String {
    format!("bitcast<{}>({e})", vec(n, "f32"))
}

fn i(e: &str, n: u32) -> String {
    format!("bitcast<{}>({e})", vec(n, "i32"))
}

/// Back to `u32` from `f32` or `i32` values.
fn u(e: &str, n: u32) -> String {
    format!("bitcast<{}>({e})", vec(n, "u32"))
}

impl Emitter<'_> {
    /// Source `k` of `alu` as `n` components.
    fn alu_src(&self, alu: *const nir_alu_instr, k: usize, n: u32) -> String {
        let s = nir::alu_src(alu, k);
        let def = s.src.ssa;
        let (dn, bits) = unsafe { ((*def).num_components as u32, (*def).bit_size) };
        let nm = name(def);
        if dn == 1 {
            if n == 1 {
                nm
            } else {
                format!("{}({nm})", vec(n, if bits == 1 { "bool" } else { "u32" }))
            }
        } else {
            let sw: String = (0..n as usize)
                .map(|c| SWIZZLE[s.swizzle[c] as usize & 3])
                .collect();
            format!("{nm}.{sw}")
        }
    }

    pub fn alu(&mut self, alu: *mut nir_alu_instr) -> Result<(), String> {
        let op = unsafe { (*alu).op };
        let opname = nir::op_name(op);
        let info = nir::op_info(op);
        let def = unsafe { &(*alu).def };
        let n = def.num_components as u32;
        let inputs = info.num_inputs as usize;
        let sizes: [u32; 4] = core::array::from_fn(|k| {
            if k < inputs && info.input_sizes[k] != 0 {
                info.input_sizes[k] as u32
            } else {
                n
            }
        });
        let a: [String; 4] = core::array::from_fn(|k| {
            if k < inputs {
                self.alu_src(alu, k, sizes[k])
            } else {
                String::new()
            }
        });
        let m = sizes[0];
        let src_bool = inputs > 0 && unsafe { (*nir::alu_src(alu, 0).src.ssa).bit_size } == 1;
        let float2 = |op: &str| u(&format!("{} {op} {}", f(&a[0], m), f(&a[1], m)), n);
        let fcall1 = |func: &str| u(&format!("{func}({})", f(&a[0], m)), n);
        let fcall2 = |func: &str| u(&format!("{func}({}, {})", f(&a[0], m), f(&a[1], m)), n);
        let fcmp = |op: &str| format!("({} {op} {})", f(&a[0], m), f(&a[1], m));
        let icmp = |op: &str| format!("({} {op} {})", i(&a[0], m), i(&a[1], m));
        let ucmp = |op: &str| format!("({} {op} {})", a[0], a[1]);
        let iop2 = |op: &str| u(&format!("{} {op} {}", i(&a[0], m), i(&a[1], m)), n);
        let icall2 = |func: &str| u(&format!("{func}({}, {})", i(&a[0], m), i(&a[1], m)), n);
        let expr = match opname {
            "mov" | "f2f32" | "i2i32" | "u2u32" | "b2b1" => a[0].clone(),
            "vec2" | "vec3" | "vec4" => {
                format!("{}({})", super::emit::ty(def)?, a[..inputs].join(", "))
            }
            "fadd" => float2("+"),
            "fsub" => float2("-"),
            "fmul" | "fmulz" => float2("*"),
            "fdiv" => float2("/"),
            "fneg" => u(&format!("-{}", f(&a[0], m)), n),
            "fabs" => fcall1("abs"),
            "fsign" => fcall1("sign"),
            "ffloor" => fcall1("floor"),
            "fceil" => fcall1("ceil"),
            "ftrunc" => fcall1("trunc"),
            "fround_even" => fcall1("round"),
            "ffract" => fcall1("fract"),
            "fsqrt" => fcall1("sqrt"),
            "frsq" => fcall1("inverseSqrt"),
            "frcp" => u(&format!("1.0 / {}", f(&a[0], m)), n),
            "fexp2" => fcall1("exp2"),
            "flog2" => fcall1("log2"),
            "fsin" => fcall1("sin"),
            "fcos" => fcall1("cos"),
            "fsat" => fcall1("saturate"),
            "fddx" => fcall1("dpdx"),
            "fddx_fine" => fcall1("dpdxFine"),
            "fddx_coarse" => fcall1("dpdxCoarse"),
            "fddy" => fcall1("dpdy"),
            "fddy_fine" => fcall1("dpdyFine"),
            "fddy_coarse" => fcall1("dpdyCoarse"),
            "fquantize2f16" => fcall1("quantizeToF16"),
            "fmin" => fcall2("min"),
            "fmax" => fcall2("max"),
            "fpow" => fcall2("pow"),
            "ffma" | "ffmaz" => u(
                &format!("fma({}, {}, {})", f(&a[0], m), f(&a[1], m), f(&a[2], m)),
                n,
            ),
            "flrp" => u(
                &format!("mix({}, {}, {})", f(&a[0], m), f(&a[1], m), f(&a[2], m)),
                n,
            ),
            "fdot2" | "fdot3" | "fdot4" => {
                let d = format!("dot({}, {})", f(&a[0], m), f(&a[1], m));
                if n == 1 {
                    u(&d, 1)
                } else {
                    format!("{}({})", vec(n, "u32"), u(&d, 1))
                }
            }
            "frexp_sig" => u(&format!("frexp({}).fract", f(&a[0], m)), n),
            "frexp_exp" => u(&format!("frexp({}).exp", f(&a[0], m)), n),
            "flt" => fcmp("<"),
            "fge" => fcmp(">="),
            "feq" => fcmp("=="),
            "fneu" => fcmp("!="),
            "fltu" => format!("!({} >= {})", f(&a[0], m), f(&a[1], m)),
            "fgeu" => format!("!({} < {})", f(&a[0], m), f(&a[1], m)),
            "fequ" => {
                format!("!({} != {})", f(&a[0], m), f(&a[1], m))
                    + &format!(" | ({0} != {0}) | ({1} != {1})", f(&a[0], m), f(&a[1], m))
            }
            "fneo" => format!(
                "({0} != {1}) & ({0} == {0}) & ({1} == {1})",
                f(&a[0], m),
                f(&a[1], m)
            ),
            "iadd" => format!("{} + {}", a[0], a[1]),
            "isub" => format!("{} - {}", a[0], a[1]),
            "imul" => format!("{} * {}", a[0], a[1]),
            "udiv" => format!("{} / {}", a[0], a[1]),
            "umod" => format!("{} % {}", a[0], a[1]),
            "idiv" => iop2("/"),
            "irem" => iop2("%"),
            "imod" => {
                let (x, y) = (i(&a[0], m), i(&a[1], m));
                let r = format!("({x} % {y})");
                u(
                    &format!(
                        "select({r}, {r} + {y}, ({r} != {z}) & (({r} < {z}) != ({y} < {z})))",
                        z = format!("{}()", vec(m, "i32"))
                    ),
                    n,
                )
            }
            "iand" => format!("{} & {}", a[0], a[1]),
            "ior" => format!("{} | {}", a[0], a[1]),
            "ixor" if src_bool => format!("{} != {}", a[0], a[1]),
            "ixor" => format!("{} ^ {}", a[0], a[1]),
            "inot" if src_bool => format!("!{}", a[0]),
            "inot" => format!("~{}", a[0]),
            "ineg" => u(&format!("-{}", i(&a[0], m)), n),
            "ishl" => format!("{} << {}", a[0], a[1]),
            "ushr" => format!("{} >> {}", a[0], a[1]),
            "ishr" => u(&format!("{} >> {}", i(&a[0], m), a[1]), n),
            "umin" => format!("min({}, {})", a[0], a[1]),
            "umax" => format!("max({}, {})", a[0], a[1]),
            "imin" => icall2("min"),
            "imax" => icall2("max"),
            "ieq" => ucmp("=="),
            "ine" => ucmp("!="),
            "ult" => ucmp("<"),
            "uge" => ucmp(">="),
            "ilt" => icmp("<"),
            "ige" => icmp(">="),
            "bit_count" => format!("countOneBits({})", a[0]),
            "ufind_msb" => format!("firstLeadingBit({})", a[0]),
            "ifind_msb" => u(&format!("firstLeadingBit({})", i(&a[0], m)), n),
            "find_lsb" => format!("firstTrailingBit({})", a[0]),
            "bitfield_reverse" => format!("reverseBits({})", a[0]),
            "ubfe" | "ubitfield_extract" => format!("extractBits({}, {}, {})", a[0], a[1], a[2]),
            "ibfe" | "ibitfield_extract" => u(
                &format!("extractBits({}, {}, {})", i(&a[0], m), a[1], a[2]),
                n,
            ),
            "bitfield_insert" => format!("insertBits({}, {}, {}, {})", a[0], a[1], a[2], a[3]),
            "bfi" => format!(
                "(({1} << firstTrailingBit({0})) & {0}) | ({2} & ~{0})",
                a[0], a[1], a[2]
            ),
            "bfm" => format!("(((1u << {0}) - 1u) << {1})", a[0], a[1]),
            "f2i32" => u(&format!("{}({})", vec(n, "i32"), f(&a[0], m)), n),
            "f2u32" => format!("{}({})", vec(n, "u32"), f(&a[0], m)),
            "i2f32" => u(&format!("{}({})", vec(n, "f32"), i(&a[0], m)), n),
            "u2f32" => u(&format!("{}({})", vec(n, "f32"), a[0]), n),
            "b2f32" => {
                let t = vec(n, "u32");
                format!("select({t}(0u), {t}(0x3f800000u), {})", a[0])
            }
            "b2i32" => {
                let t = vec(n, "u32");
                format!("select({t}(0u), {t}(1u), {})", a[0])
            }
            "i2b1" => format!("{} != {}(0u)", a[0], vec(m, "u32")),
            "f2b1" => format!("{} != {}(0.0)", f(&a[0], m), vec(m, "f32")),
            "bcsel" => format!("select({}, {}, {})", a[2], a[1], a[0]),
            "fcsel" => format!("select({}, {}, {} != 0.0)", a[2], a[1], f(&a[0], m)),
            "pack_unorm_4x8" => format!("pack4x8unorm({})", f(&a[0], 4)),
            "pack_snorm_4x8" => format!("pack4x8snorm({})", f(&a[0], 4)),
            "pack_unorm_2x16" => format!("pack2x16unorm({})", f(&a[0], 2)),
            "pack_snorm_2x16" => format!("pack2x16snorm({})", f(&a[0], 2)),
            "pack_half_2x16" => format!("pack2x16float({})", f(&a[0], 2)),
            "unpack_unorm_4x8" => u(&format!("unpack4x8unorm({})", a[0]), 4),
            "unpack_snorm_4x8" => u(&format!("unpack4x8snorm({})", a[0]), 4),
            "unpack_unorm_2x16" => u(&format!("unpack2x16unorm({})", a[0]), 2),
            "unpack_snorm_2x16" => u(&format!("unpack2x16snorm({})", a[0]), 2),
            "unpack_half_2x16" => u(&format!("unpack2x16float({})", a[0]), 2),
            other => return Err(format!("the ALU operation {other}")),
        };
        self.set(def, &expr)
    }
}
