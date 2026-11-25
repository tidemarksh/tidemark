//! Writing a stage as a WGSL module: its resources, its interface (structs of inputs and outputs), and its entry point,
//! whose body is NIR's control flow (structured: if, loop, break, continue) with each value in a variable of its own
//! (`_N`; NIR's registers `r_N`), so that a value made in a nested block can be used after it, as NIR allows.

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use tm_mesa_sys::*;

use super::interface::{self, Interface, Interp, Io};
use super::{nir, prepare};
use crate::layout::Layout;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base {
    Float,
    Uint,
    Sint,
}

impl Base {
    pub fn scalar(self) -> &'static str {
        match self {
            Base::Float => "f32",
            Base::Uint => "u32",
            Base::Sint => "i32",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// A texture's dimension, as WebGPU's views have them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dim {
    D1,
    D2,
    D2Array,
    Cube,
    CubeArray,
    D3,
}

/// What a texture holds, as WebGPU's bind group layouts say it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sample {
    Float,
    Uint,
    Sint,
    Depth,
}

/// A resource a stage uses, at its WebGPU group and binding.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Resource {
    Uniform {
        size: u32,
    },
    Storage {
        read_only: bool,
    },
    Texture {
        sample: Sample,
        dim: Dim,
        multisampled: bool,
    },
    Sampler {
        comparison: bool,
    },
}

/// A stage as WGSL.
#[derive(Debug)]
pub struct Translated {
    pub stage: Stage,
    pub wgsl: String,
    /// (group, binding) → what
    pub resources: BTreeMap<(u32, u32), Resource>,
    /// a vertex stage's inputs: location and type
    pub vertex_inputs: Vec<(u32, Base)>,
    /// a fragment stage's colour outputs: location and type
    pub color_outputs: Vec<(u32, Base)>,
}

pub struct Emitter<'a> {
    pub stage: Stage,
    pub layout: &'a Layout,
    pub iface: &'a Interface,
    /// the varyings between the stages, by location (the fragment stage's)
    pub varyings: &'a BTreeMap<u32, Io>,
    pub body: String,
    depth: usize,
    /// each value's variable and its type
    pub vars: BTreeMap<u32, String>,
    pub regs: BTreeMap<u32, String>,
    pub resources: BTreeMap<(u32, u32), Resource>,
    /// builtins read
    pub builtins: BTreeSet<&'static str>,
    /// builtins written (fragment depth, sample mask)
    pub outputs: BTreeSet<&'static str>,
    pub helpers: BTreeSet<String>,
    pub scratch: u32,
}

/// `vecN<T>` or `T`.
pub fn vec(n: u32, t: &str) -> String {
    if n == 1 {
        t.to_string()
    } else {
        format!("vec{n}<{t}>")
    }
}

/// A value's WGSL type.
pub fn ty(def: *const nir_def) -> Result<String, String> {
    let (n, bits) = unsafe { ((*def).num_components as u32, (*def).bit_size) };
    match bits {
        1 => Ok(vec(n, "bool")),
        32 => Ok(vec(n, "u32")),
        b => Err(format!("{b}-bit values")),
    }
}

pub fn name(def: *const nir_def) -> String {
    format!("_{}", unsafe { (*def).index })
}

pub const SWIZZLE: [char; 4] = ['x', 'y', 'z', 'w'];

impl<'a> Emitter<'a> {
    pub fn line(&mut self, s: &str) {
        for _ in 0..self.depth + 1 {
            self.body.push_str("    ");
        }
        self.body.push_str(s);
        self.body.push('\n');
    }

    /// Set value `def` to `expr`.
    pub fn set(&mut self, def: *const nir_def, expr: &str) -> Result<(), String> {
        let t = ty(def)?;
        let n = name(def);
        self.vars.insert(unsafe { (*def).index }, t);
        self.line(&format!("{n} = {expr};"));
        Ok(())
    }

    /// A constant as WGSL.
    fn literal(&self, k: *const nir_load_const_instr) -> Result<String, String> {
        let def = unsafe { &(*k).def };
        let n = def.num_components as usize;
        let mut parts = Vec::new();
        for c in 0..n {
            let v = unsafe { *(*k).value.as_ptr().add(c) };
            parts.push(match def.bit_size {
                1 => (if unsafe { v.b } { "true" } else { "false" }).to_string(),
                32 => format!("0x{:x}u", unsafe { v.u32_ }),
                b => return Err(format!("{b}-bit constants")),
            });
        }
        Ok(if n == 1 {
            parts.remove(0)
        } else {
            format!("{}({})", ty(def)?, parts.join(", "))
        })
    }

    fn zero(def: *const nir_def) -> Result<String, String> {
        let t = ty(def)?;
        Ok(format!("{t}()"))
    }

    fn cf_list(&mut self, list: *const exec_list) -> Result<(), String> {
        for node in nir::list::<nir_cf_node>(list) {
            unsafe {
                match (*node).type_ {
                    nir_cf_node_type_nir_cf_node_block => {
                        let b = node as *mut nir_block;
                        for i in nir::list::<nir_instr>(&(*b).instr_list) {
                            self.instr(i)?;
                        }
                    }
                    nir_cf_node_type_nir_cf_node_if => {
                        let nif = node as *mut nir_if;
                        let c = name((*nif).condition.ssa);
                        self.line(&format!("if ({c}) {{"));
                        self.depth += 1;
                        self.cf_list(&(*nif).then_list)?;
                        self.depth -= 1;
                        self.line("} else {");
                        self.depth += 1;
                        self.cf_list(&(*nif).else_list)?;
                        self.depth -= 1;
                        self.line("}");
                    }
                    nir_cf_node_type_nir_cf_node_loop => {
                        let l = node as *mut nir_loop;
                        self.line("loop {");
                        self.depth += 1;
                        self.cf_list(&(*l).body)?;
                        self.depth -= 1;
                        self.line("}");
                    }
                    t => return Err(format!("control flow node {t}")),
                }
            }
        }
        Ok(())
    }

    fn instr(&mut self, i: *mut nir_instr) -> Result<(), String> {
        unsafe {
            match (*i).type_ {
                nir_instr_type_nir_instr_type_alu => self.alu(i as *mut nir_alu_instr),
                nir_instr_type_nir_instr_type_intrinsic => {
                    self.intrinsic(i as *mut nir_intrinsic_instr)
                }
                nir_instr_type_nir_instr_type_tex => self.tex(i as *mut nir_tex_instr),
                nir_instr_type_nir_instr_type_load_const => {
                    let k = i as *mut nir_load_const_instr;
                    let lit = self.literal(k)?;
                    self.set(&(*k).def, &lit)
                }
                nir_instr_type_nir_instr_type_undef => {
                    let u = i as *mut nir_undef_instr;
                    let z = Self::zero(&(*u).def)?;
                    self.set(&(*u).def, &z)
                }
                // (resolved where they are used: textures, samplers)
                nir_instr_type_nir_instr_type_deref => Ok(()),
                nir_instr_type_nir_instr_type_jump => {
                    let j = i as *mut nir_jump_instr;
                    match (*j).type_ {
                        nir_jump_type_nir_jump_break => self.line("break;"),
                        nir_jump_type_nir_jump_continue => self.line("continue;"),
                        nir_jump_type_nir_jump_halt => self.line("discard;"),
                        nir_jump_type_nir_jump_return => {
                            let r = self.ret();
                            self.line(&r);
                        }
                        t => return Err(format!("jump {t}")),
                    }
                    Ok(())
                }
                t => Err(format!("instruction type {t}")),
            }
        }
    }

    /// The statement that ends the entry point.
    fn ret(&self) -> String {
        match self.stage {
            Stage::Vertex => "return finish();".to_string(),
            Stage::Fragment if self.has_outputs() => "return vout;".to_string(),
            Stage::Fragment => "return;".to_string(),
        }
    }

    fn has_outputs(&self) -> bool {
        self.stage == Stage::Vertex || !self.color_outputs().is_empty() || !self.outputs.is_empty()
    }

    pub fn color_outputs(&self) -> Vec<(u32, Base)> {
        let mut v: Vec<(u32, Base)> = self
            .iface
            .outputs
            .iter()
            .filter(|o| o.slot >= gl_frag_result_FRAG_RESULT_DATA0)
            .map(|o| (o.slot - gl_frag_result_FRAG_RESULT_DATA0, o.base))
            .collect();
        v.sort_by_key(|c| c.0);
        v.dedup_by_key(|c| c.0);
        v
    }

    pub fn vertex_inputs(&self) -> Vec<(u32, Base)> {
        let mut v: Vec<(u32, Base)> = self
            .iface
            .inputs
            .iter()
            .filter(|o| o.slot >= gl_vert_attrib_VERT_ATTRIB_GENERIC0)
            .map(|o| (o.slot - gl_vert_attrib_VERT_ATTRIB_GENERIC0, o.base))
            .collect();
        v.sort_by_key(|c| c.0);
        v.dedup_by_key(|c| c.0);
        v
    }

    fn interpolation(io: &Io) -> String {
        let at = if io.centroid {
            ", centroid"
        } else if io.sample {
            ", sample"
        } else {
            ""
        };
        match io.interp {
            Interp::Flat => "@interpolate(flat) ".to_string(),
            Interp::Linear => format!("@interpolate(linear{at}) "),
            Interp::Perspective if !at.is_empty() => format!("@interpolate(perspective{at}) "),
            Interp::Perspective => String::new(),
        }
    }

    /// The whole module.
    fn module(&self) -> String {
        let mut m = String::from("diagnostic(off, derivative_uniformity);\n\n");
        for ((g, b), r) in &self.resources {
            let decl = match r {
                Resource::Uniform { size } => format!(
                    "var<uniform> ubo_{g}_{b}: array<vec4<u32>, {}>",
                    size.div_ceil(16).max(1)
                ),
                Resource::Storage { read_only: true } => {
                    format!("var<storage, read> ssbo_{g}_{b}: array<u32>")
                }
                Resource::Storage { read_only: false } => {
                    format!("var<storage, read_write> ssbo_{g}_{b}: array<u32>")
                }
                Resource::Texture {
                    sample,
                    dim,
                    multisampled,
                } => format!(
                    "var t_{g}_{b}: {}",
                    texture_type(*sample, *dim, *multisampled)
                ),
                Resource::Sampler { comparison: false } => format!("var s_{g}_{b}: sampler"),
                Resource::Sampler { comparison: true } => {
                    format!("var s_{g}_{b}: sampler_comparison")
                }
            };
            let _ = writeln!(m, "@group({g}) @binding({b}) {decl};");
        }
        if self.scratch > 0 {
            let _ = writeln!(
                m,
                "var<private> scratch: array<u32, {}>;",
                self.scratch.div_ceil(4)
            );
        }
        for h in &self.helpers {
            m.push_str(h);
            m.push('\n');
        }
        // the interface
        let mut ins: Vec<String> = Vec::new();
        let mut outs: Vec<String> = Vec::new();
        match self.stage {
            Stage::Vertex => {
                for b in &self.builtins {
                    ins.push(format!("@builtin({b}) {b}: u32"));
                }
                for (l, base) in self.vertex_inputs() {
                    ins.push(format!("@location({l}) a_{l}: vec4<{}>", base.scalar()));
                }
                outs.push("@builtin(position) position: vec4<f32>".to_string());
                for (l, io) in self.varyings {
                    outs.push(format!(
                        "@location({l}) {}v_{l}: vec4<{}>",
                        Self::interpolation(io),
                        io.base.scalar()
                    ));
                }
            }
            Stage::Fragment => {
                for b in &self.builtins {
                    let t = match *b {
                        "position" => "vec4<f32>",
                        "front_facing" => "bool",
                        _ => "u32",
                    };
                    ins.push(format!("@builtin({b}) {b}: {t}"));
                }
                for (l, io) in self.varyings {
                    ins.push(format!(
                        "@location({l}) {}v_{l}: vec4<{}>",
                        Self::interpolation(io),
                        io.base.scalar()
                    ));
                }
                for (l, base) in self.color_outputs() {
                    outs.push(format!("@location({l}) c_{l}: vec4<{}>", base.scalar()));
                }
                for o in &self.outputs {
                    let t = if *o == "frag_depth" { "f32" } else { "u32" };
                    outs.push(format!("@builtin({o}) {o}: {t}"));
                }
            }
        }
        if !ins.is_empty() {
            let _ = writeln!(
                m,
                "struct In {{\n    {},\n}}\nvar<private> vin: In;",
                ins.join(",\n    ")
            );
        }
        if !outs.is_empty() {
            let _ = writeln!(
                m,
                "struct Out {{\n    {},\n}}\nvar<private> vout: Out;",
                outs.join(",\n    ")
            );
        }
        if self.stage == Stage::Vertex {
            // (Vulkan's clip space has y down, WebGPU's up)
            m.push_str("fn finish() -> Out {\n    var o = vout;\n    o.position.y = -o.position.y;\n    return o;\n}\n");
        }
        let (attr, params, result) = match self.stage {
            Stage::Vertex => (
                "@vertex",
                if ins.is_empty() { "" } else { "i: In" },
                " -> Out",
            ),
            Stage::Fragment => (
                "@fragment",
                if ins.is_empty() { "" } else { "i: In" },
                if outs.is_empty() { "" } else { " -> Out" },
            ),
        };
        let _ = writeln!(m, "{attr}\nfn main({params}){result} {{");
        if !ins.is_empty() {
            m.push_str("    vin = i;\n");
        }
        for (k, t) in &self.vars {
            let _ = writeln!(m, "    var _{k}: {t};");
        }
        for (k, t) in &self.regs {
            let _ = writeln!(m, "    var r_{k}: {t};");
        }
        m.push_str(&self.body);
        let _ = writeln!(m, "    {}\n}}", self.ret());
        m
    }
}

pub fn texture_type(sample: Sample, dim: Dim, multisampled: bool) -> String {
    let d = match dim {
        Dim::D1 => "1d",
        Dim::D2 => "2d",
        Dim::D2Array => "2d_array",
        Dim::Cube => "cube",
        Dim::CubeArray => "cube_array",
        Dim::D3 => "3d",
    };
    match (sample, multisampled) {
        (Sample::Depth, true) => "texture_depth_multisampled_2d".to_string(),
        (Sample::Depth, false) => format!("texture_depth_{d}"),
        (s, ms) => {
            let t = match s {
                Sample::Uint => "u32",
                Sample::Sint => "i32",
                _ => "f32",
            };
            if ms {
                format!("texture_multisampled_2d<{t}>")
            } else {
                format!("texture_{d}<{t}>")
            }
        }
    }
}

/// Translate a pipeline's stages (NIR, as Mesa made it from SPIR-V) with `layout`. NIR is changed (`prepare`).
pub fn translate(
    stages: &[(Stage, *mut nir_shader)],
    layout: &Layout,
) -> Result<Vec<Translated>, String> {
    let interfaces: Vec<Interface> = stages.iter().map(|(_, s)| interface::read(*s)).collect();
    // the varyings: the fragment stage's inputs (the vertex stage writes what it has of them), else the vertex
    // stage's outputs
    let mut varyings: BTreeMap<u32, Io> = BTreeMap::new();
    let source = stages
        .iter()
        .position(|(s, _)| *s == Stage::Fragment)
        .map(|k| &interfaces[k].inputs)
        .or_else(|| {
            stages
                .iter()
                .position(|(s, _)| *s == Stage::Vertex)
                .map(|k| &interfaces[k].outputs)
        });
    if let Some(ios) = source {
        for io in ios {
            if io.slot >= gl_varying_slot_VARYING_SLOT_VAR0 {
                varyings.insert(io.slot - gl_varying_slot_VARYING_SLOT_VAR0, *io);
            }
        }
    }
    let mut out = Vec::new();
    for (k, (stage, s)) in stages.iter().enumerate() {
        prepare::prepare(*s);
        let mut e = Emitter {
            stage: *stage,
            layout,
            iface: &interfaces[k],
            varyings: &varyings,
            body: String::new(),
            depth: 0,
            vars: BTreeMap::new(),
            regs: BTreeMap::new(),
            resources: BTreeMap::new(),
            builtins: BTreeSet::new(),
            outputs: BTreeSet::new(),
            helpers: BTreeSet::new(),
            scratch: unsafe { (**s).scratch_size },
        };
        let entry = nir::entry(*s).ok_or("no entry point")?;
        e.cf_list(unsafe { &(*entry).body })
            .map_err(|why| format!("{stage:?} stage: {why}"))?;
        out.push(Translated {
            stage: *stage,
            wgsl: e.module(),
            vertex_inputs: e.vertex_inputs(),
            color_outputs: e.color_outputs(),
            resources: e.resources,
        });
    }
    Ok(out)
}

/// The NIR options this compiler wants.
pub fn options() -> nir_shader_compiler_options {
    prepare::options()
}
