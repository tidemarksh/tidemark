//! NIR's intrinsics: inputs and outputs (the interface structs), buffers (word arrays at byte offsets), builtins,
//! registers, scratch memory, discard.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tm_mesa_sys::*;

use super::emit::{Base, Emitter, Resource, SWIZZLE, Stage, name, ty, vec};
use super::nir::{self, index, intrinsic_src as src};
use crate::layout::Part;

/// Components `c..c+n` as a swizzle.
fn swizzle(c: u32, n: u32) -> String {
    (c..c + n).map(|k| SWIZZLE[k as usize & 3]).collect()
}

/// Component `k` of value `v` with `n` components.
fn component(v: &str, n: u32, k: u32) -> String {
    if n == 1 {
        v.into()
    } else {
        format!("{v}.{}", SWIZZLE[k as usize])
    }
}

impl Emitter<'_> {
    /// The Vulkan (set, binding, element) a buffer's index comes from (through `vulkan_resource_index`).
    fn buffer_of(&self, mut d: *mut nir_def) -> Result<(u32, u32, u32), String> {
        let mut extra = 0;
        loop {
            let i = nir::def_instr(d);
            unsafe {
                match (*i).type_ {
                    nir_instr_type_nir_instr_type_alu => {
                        let alu = i as *mut nir_alu_instr;
                        let op = nir::op_name((*alu).op);
                        if op != "mov" && !op.starts_with("vec") {
                            return Err(format!("a buffer index made by {op}"));
                        }
                        d = nir::alu_src(alu, 0).src.ssa;
                    }
                    nir_instr_type_nir_instr_type_intrinsic => {
                        let intr = i as *mut nir_intrinsic_instr;
                        match nir::intrinsic_name(intr) {
                            "load_vulkan_descriptor" => d = src(intr, 0),
                            "vulkan_resource_reindex" => {
                                extra += nir::const_u32(src(intr, 1), 0)
                                    .ok_or("a buffer array indexed by a value")?;
                                d = src(intr, 0);
                            }
                            "vulkan_resource_index" => {
                                let set =
                                    index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_DESC_SET)
                                        .unwrap_or(0) as u32;
                                let binding =
                                    index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_BINDING)
                                        .unwrap_or(0) as u32;
                                let element = nir::const_u32(src(intr, 0), 0)
                                    .ok_or("a buffer array indexed by a value")?;
                                return Ok((set, binding, element + extra));
                            }
                            other => return Err(format!("a buffer index from {other}")),
                        }
                    }
                    t => return Err(format!("a buffer index from instruction type {t}")),
                }
            }
        }
    }

    /// The WebGPU (group, binding) of a buffer's index.
    fn buffer_binding(&self, d: *mut nir_def) -> Result<(u32, u32, u32, u32), String> {
        let (set, binding, element) = self.buffer_of(d)?;
        let s = self
            .layout
            .sets
            .get(set as usize)
            .ok_or_else(|| format!("set {set} is not in the layout"))?;
        let (w, _) = s
            .wgpu(binding, element, Part::Texture)
            .ok_or_else(|| format!("binding {binding} is not in set {set}"))?;
        Ok((set, w, set, binding))
    }

    /// `n` words at byte offset `off` read by `load(o)`.
    fn words(load: &str, off: &str, n: u32) -> String {
        if n == 1 {
            format!("{load}({off})")
        } else {
            let parts: Vec<String> = (0..n)
                .map(|k| format!("{load}({off} + {}u)", 4 * k))
                .collect();
            format!("vec{n}<u32>({})", parts.join(", "))
        }
    }

    fn ubo_loader(&mut self, g: u32, b: u32) -> String {
        let f = format!("load_ubo_{g}_{b}");
        self.helpers.insert(format!(
            "fn {f}(o: u32) -> u32 {{\n    return ubo_{g}_{b}[o >> 4u][(o >> 2u) & 3u];\n}}"
        ));
        f
    }

    fn io_slot(intr: *const nir_intrinsic_instr) -> u32 {
        index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_IO_SEMANTICS).unwrap_or(0) as u32 & 0x7f
    }

    pub fn intrinsic(&mut self, intr: *mut nir_intrinsic_instr) -> Result<(), String> {
        let iname = nir::intrinsic_name(intr);
        let def = unsafe { &(*intr).def };
        let n = def.num_components as u32;
        let comp =
            index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_COMPONENT).unwrap_or(0) as u32;
        match iname {
            // (a buffer's address: its index is resolved where it is used, its offset starts at 0)
            "vulkan_resource_index" => self.set(def, &format!("{}()", vec(n, "u32"))),
            "vulkan_resource_reindex" | "load_vulkan_descriptor" => {
                self.set(def, &name(src(intr, 0)))
            }
            "load_input" => {
                if nir::const_u32(src(intr, 0), 0) != Some(0) {
                    return Err("an input indexed by a value".into());
                }
                let slot = Self::io_slot(intr);
                let field = match self.stage {
                    Stage::Vertex => {
                        format!("vin.a_{}", slot - gl_vert_attrib_VERT_ATTRIB_GENERIC0)
                    }
                    Stage::Fragment => {
                        let l = slot
                            .checked_sub(gl_varying_slot_VARYING_SLOT_VAR0)
                            .ok_or_else(|| format!("the fragment input slot {slot}"))?;
                        format!("vin.v_{l}")
                    }
                };
                let e = format!("bitcast<{}>({field}.{})", vec(n, "u32"), swizzle(comp, n));
                self.set(def, &e)
            }
            "ddx" | "ddy" | "ddx_fine" | "ddy_fine" | "ddx_coarse" | "ddy_coarse" => {
                let func = match iname {
                    "ddx" => "dpdx",
                    "ddy" => "dpdy",
                    "ddx_fine" => "dpdxFine",
                    "ddy_fine" => "dpdyFine",
                    "ddx_coarse" => "dpdxCoarse",
                    _ => "dpdyCoarse",
                };
                let e = format!(
                    "bitcast<{}>({func}(bitcast<{}>({})))",
                    vec(n, "u32"),
                    vec(n, "f32"),
                    name(src(intr, 0))
                );
                self.set(def, &e)
            }
            "load_output" => {
                if nir::const_u32(src(intr, 0), 0) != Some(0) {
                    return Err("an output indexed by a value".into());
                }
                let slot = Self::io_slot(intr);
                let field = match self.stage {
                    Stage::Vertex if slot == gl_varying_slot_VARYING_SLOT_POS => {
                        "vout.position".into()
                    }
                    Stage::Vertex
                        if slot >= gl_varying_slot_VARYING_SLOT_VAR0
                            && self
                                .varyings
                                .contains_key(&(slot - gl_varying_slot_VARYING_SLOT_VAR0)) =>
                    {
                        format!("vout.v_{}", slot - gl_varying_slot_VARYING_SLOT_VAR0)
                    }
                    Stage::Fragment if slot >= gl_frag_result_FRAG_RESULT_DATA0 => {
                        format!("vout.c_{}", slot - gl_frag_result_FRAG_RESULT_DATA0)
                    }
                    // (an output no one reads: what it holds does not matter)
                    _ => return self.set(def, &format!("{}()", vec(n, "u32"))),
                };
                let e = format!("bitcast<{}>({field}.{})", vec(n, "u32"), swizzle(comp, n));
                self.set(def, &e)
            }
            "store_output" => {
                if nir::const_u32(src(intr, 1), 0) != Some(0) {
                    return Err("an output indexed by a value".into());
                }
                let slot = Self::io_slot(intr);
                let value = src(intr, 0);
                let vn = unsafe { (*value).num_components } as u32;
                let mask = index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_WRITE_MASK)
                    .unwrap_or(0xf) as u32;
                let (field, base): (String, Base) = match self.stage {
                    Stage::Vertex if slot == gl_varying_slot_VARYING_SLOT_POS => {
                        ("vout.position".into(), Base::Float)
                    }
                    Stage::Vertex if slot >= gl_varying_slot_VARYING_SLOT_VAR0 => {
                        let l = slot - gl_varying_slot_VARYING_SLOT_VAR0;
                        match self.varyings.get(&l) {
                            Some(io) => (format!("vout.v_{l}"), io.base),
                            // (not read by the fragment stage)
                            None => return Ok(()),
                        }
                    }
                    // (point size, clip distances: WebGPU has none)
                    Stage::Vertex => return Ok(()),
                    Stage::Fragment if slot >= gl_frag_result_FRAG_RESULT_DATA0 => {
                        let l = slot - gl_frag_result_FRAG_RESULT_DATA0;
                        let base = self
                            .color_outputs()
                            .iter()
                            .find(|c| c.0 == l)
                            .map_or(Base::Float, |c| c.1);
                        (format!("vout.c_{l}"), base)
                    }
                    Stage::Fragment if slot == gl_frag_result_FRAG_RESULT_DEPTH => {
                        self.outputs.insert("frag_depth");
                        let v = name(value);
                        self.line(&format!(
                            "vout.frag_depth = bitcast<f32>({});",
                            component(&v, vn, 0)
                        ));
                        return Ok(());
                    }
                    Stage::Fragment if slot == gl_frag_result_FRAG_RESULT_SAMPLE_MASK => {
                        self.outputs.insert("sample_mask");
                        let v = name(value);
                        self.line(&format!("vout.sample_mask = {};", component(&v, vn, 0)));
                        return Ok(());
                    }
                    Stage::Fragment => return Err(format!("the fragment output slot {slot}")),
                };
                let v = name(value);
                for k in 0..vn {
                    if mask & (1 << k) != 0 {
                        let c = SWIZZLE[(comp + k) as usize & 3];
                        self.line(&format!(
                            "{field}.{c} = bitcast<{}>({});",
                            base.scalar(),
                            component(&v, vn, k)
                        ));
                    }
                }
                Ok(())
            }
            "load_vertex_id" | "load_vertex_id_zero_base" => {
                self.builtins.insert("vertex_index");
                self.set(def, "vin.vertex_index")
            }
            "load_instance_id" => {
                self.builtins.insert("instance_index");
                self.set(def, "vin.instance_index")
            }
            // (WebGPU's indices include the draw's first vertex and instance; these alone are not known)
            "load_base_vertex" | "load_first_vertex" | "load_base_instance" | "load_draw_id"
            | "load_view_index" | "load_layer_id" => self.set(def, "0u"),
            "load_frag_coord" => {
                self.builtins.insert("position");
                self.set(def, "bitcast<vec4<u32>>(vin.position)")
            }
            "load_front_face" => {
                self.builtins.insert("front_facing");
                self.set(def, "vin.front_facing")
            }
            "load_sample_id" => {
                self.builtins.insert("sample_index");
                self.set(def, "vin.sample_index")
            }
            "load_sample_mask_in" => {
                self.builtins.insert("sample_mask");
                self.set(def, "vin.sample_mask")
            }
            "load_helper_invocation" | "is_helper_invocation" => self.set(def, "false"),
            "load_ubo" => {
                let (g, b, set, binding) = self.buffer_binding(src(intr, 0))?;
                let size = self
                    .iface
                    .ubo_sizes
                    .get(&(set, binding))
                    .copied()
                    .unwrap_or(16);
                self.resources.insert((g, b), Resource::Uniform { size });
                let f = self.ubo_loader(g, b);
                let e = Self::words(&f, &name(src(intr, 1)), n);
                self.set(def, &e)
            }
            "load_ssbo" => {
                let (g, b, set, binding) = self.buffer_binding(src(intr, 0))?;
                let read_only = self
                    .iface
                    .ssbo_read_only
                    .get(&(set, binding))
                    .copied()
                    .unwrap_or(false)
                    || self.stage == Stage::Vertex;
                self.resources
                    .insert((g, b), Resource::Storage { read_only });
                let off = name(src(intr, 1));
                let parts: Vec<String> = (0..n)
                    .map(|k| format!("ssbo_{g}_{b}[({off} >> 2u) + {k}u]"))
                    .collect();
                let e = if n == 1 {
                    parts[0].clone()
                } else {
                    format!("vec{n}<u32>({})", parts.join(", "))
                };
                self.set(def, &e)
            }
            "store_ssbo" => {
                let (g, b, _, _) = self.buffer_binding(src(intr, 1))?;
                if self.stage == Stage::Vertex {
                    return Err("a vertex stage that writes a storage buffer".into());
                }
                self.resources
                    .insert((g, b), Resource::Storage { read_only: false });
                let value = src(intr, 0);
                let vn = unsafe { (*value).num_components } as u32;
                let mask = index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_WRITE_MASK)
                    .unwrap_or(0xf) as u32;
                let (v, off) = (name(value), name(src(intr, 2)));
                for k in 0..vn {
                    if mask & (1 << k) != 0 {
                        self.line(&format!(
                            "ssbo_{g}_{b}[({off} >> 2u) + {k}u] = {};",
                            component(&v, vn, k)
                        ));
                    }
                }
                Ok(())
            }
            "get_ssbo_size" => {
                let (g, b, set, binding) = self.buffer_binding(src(intr, 0))?;
                let read_only = self
                    .iface
                    .ssbo_read_only
                    .get(&(set, binding))
                    .copied()
                    .unwrap_or(false)
                    || self.stage == Stage::Vertex;
                self.resources
                    .entry((g, b))
                    .or_insert(Resource::Storage { read_only });
                self.set(def, &format!("arrayLength(&ssbo_{g}_{b}) * 4u"))
            }
            "load_push_constant" => {
                let g = self.layout.push_group();
                self.resources.insert(
                    (g, 0),
                    Resource::Uniform {
                        size: self.layout.push_constants.max(16),
                    },
                );
                let f = self.ubo_loader(g, 0);
                let base =
                    index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_BASE).unwrap_or(0) as u32;
                let off = format!("({} + {base}u)", name(src(intr, 0)));
                let e = Self::words(&f, &off, n);
                self.set(def, &e)
            }
            "decl_reg" => {
                let comps = index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_NUM_COMPONENTS)
                    .unwrap_or(1) as u32;
                let bits =
                    index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_BIT_SIZE).unwrap_or(32);
                let t = match bits {
                    1 => vec(comps, "bool"),
                    32 => vec(comps, "u32"),
                    b => return Err(format!("{b}-bit registers")),
                };
                self.regs.insert(def.index, t);
                Ok(())
            }
            "load_reg" => {
                let r = unsafe { (*src(intr, 0)).index };
                self.set(def, &format!("r_{r}"))
            }
            "store_reg" => {
                let value = src(intr, 0);
                let reg = src(intr, 1);
                let (r, rn) = unsafe { ((*reg).index, (*reg).num_components as u32) };
                let vn = unsafe { (*value).num_components } as u32;
                let mask = index(intr, nir_intrinsic_index_flag_NIR_INTRINSIC_WRITE_MASK)
                    .unwrap_or(0xf) as u32;
                let v = name(value);
                let full = (1u32 << rn) - 1;
                // (decl_reg's value is the register: its components are the register's)
                let rn = self.regs.get(&r).map_or(rn, |t| {
                    if t.starts_with("vec") {
                        t.as_bytes()[3] as u32 - b'0' as u32
                    } else {
                        1
                    }
                });
                if mask & full == full || rn == 1 {
                    self.line(&format!("r_{r} = {v};"));
                } else {
                    for k in 0..vn.min(rn) {
                        if mask & (1 << k) != 0 {
                            self.line(&format!(
                                "r_{r}.{} = {};",
                                SWIZZLE[k as usize],
                                component(&v, vn, k)
                            ));
                        }
                    }
                }
                Ok(())
            }
            "load_scratch" => {
                let off = name(src(intr, 0));
                let parts: Vec<String> = (0..n)
                    .map(|k| format!("scratch[({off} >> 2u) + {k}u]"))
                    .collect();
                let e = if n == 1 {
                    parts[0].clone()
                } else {
                    format!("vec{n}<u32>({})", parts.join(", "))
                };
                self.set(def, &e)
            }
            "store_scratch" => {
                let value = src(intr, 0);
                let vn = unsafe { (*value).num_components } as u32;
                let (v, off) = (name(value), name(src(intr, 1)));
                for k in 0..vn {
                    self.line(&format!(
                        "scratch[({off} >> 2u) + {k}u] = {};",
                        component(&v, vn, k)
                    ));
                }
                Ok(())
            }
            "demote" | "terminate" | "discard" => {
                self.line("discard;");
                Ok(())
            }
            "demote_if" | "terminate_if" | "discard_if" => {
                let c = name(src(intr, 0));
                self.line(&format!("if ({c}) {{ discard; }}"));
                Ok(())
            }
            // (WebGPU orders memory in graphics stages itself)
            "barrier" => Ok(()),
            other => Err(format!(
                "the intrinsic {other} ({})",
                ty(def).unwrap_or_default()
            )),
        }
    }
}
