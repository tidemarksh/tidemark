//! NIR's texture instructions as WGSL's texture functions, on the texture and sampler of the descriptor the
//! instruction names (a combined image sampler is two WebGPU bindings).

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tm_mesa_sys::*;

use super::emit::{Dim, Emitter, Resource, SWIZZLE, Sample, name, vec};
use super::nir;
use crate::layout::{Kind, Part};

impl Emitter<'_> {
    /// The WebGPU (group, binding) of the descriptor a deref names, as `part`, and its Vulkan binding's kind.
    fn descriptor(&self, deref: *mut nir_def, part: Part) -> Result<(u32, u32, Kind), String> {
        let (var, idx) = nir::deref_var(deref).ok_or("a texture or sampler not from a variable")?;
        let element = match idx {
            None => 0,
            Some(d) => nir::const_u32(d, 0).ok_or("an array of textures indexed by a value")?,
        };
        let (set, binding) = unsafe { ((*var).data.descriptor_set, (*var).data.binding) };
        let s = self
            .layout
            .sets
            .get(set as usize)
            .ok_or_else(|| format!("set {set} is not in the layout"))?;
        let (w, b) = s
            .wgpu(binding, element, part)
            .ok_or_else(|| format!("binding {binding} is not in set {set}"))?;
        Ok((set, w, b.kind))
    }

    pub fn tex(&mut self, t: *mut nir_tex_instr) -> Result<(), String> {
        let ti = unsafe { &*t };
        let srcs: Vec<(nir_tex_src_type, *mut nir_def)> = (0..ti.num_srcs as usize)
            .map(|k| unsafe {
                let s = &*ti.src.add(k);
                (s.src_type, s.src.ssa)
            })
            .collect();
        let find = |ty: nir_tex_src_type| srcs.iter().find(|s| s.0 == ty).map(|s| s.1);
        let texture = find(nir_tex_src_type_nir_tex_src_texture_deref)
            .ok_or("a texture instruction without a texture variable")?;
        let (g, tb, _) = self.descriptor(texture, Part::Texture)?;
        let dim = match (ti.sampler_dim, ti.is_array) {
            (glsl_sampler_dim_GLSL_SAMPLER_DIM_1D, false) => Dim::D1,
            (
                glsl_sampler_dim_GLSL_SAMPLER_DIM_2D
                | glsl_sampler_dim_GLSL_SAMPLER_DIM_MS
                | glsl_sampler_dim_GLSL_SAMPLER_DIM_EXTERNAL,
                false,
            ) => Dim::D2,
            (glsl_sampler_dim_GLSL_SAMPLER_DIM_2D | glsl_sampler_dim_GLSL_SAMPLER_DIM_MS, true) => {
                Dim::D2Array
            }
            (glsl_sampler_dim_GLSL_SAMPLER_DIM_3D, false) => Dim::D3,
            (glsl_sampler_dim_GLSL_SAMPLER_DIM_CUBE, false) => Dim::Cube,
            (glsl_sampler_dim_GLSL_SAMPLER_DIM_CUBE, true) => Dim::CubeArray,
            (d, a) => return Err(format!("textures of dimension {d} (array {a})")),
        };
        let multisampled = ti.sampler_dim == glsl_sampler_dim_GLSL_SAMPLER_DIM_MS;
        let base = ti.dest_type & !(nir_alu_type_nir_type_float32 ^ nir_alu_type_nir_type_float);
        let sample = if ti.is_shadow {
            Sample::Depth
        } else if base == nir_alu_type_nir_type_int {
            Sample::Sint
        } else if base == nir_alu_type_nir_type_uint {
            Sample::Uint
        } else {
            Sample::Float
        };
        self.resources.insert(
            (g, tb),
            Resource::Texture {
                sample,
                dim,
                multisampled,
            },
        );
        let tex = format!("t_{g}_{tb}");
        // the sampler: the combined image sampler's second binding, or a sampler's own
        let sampler = match find(nir_tex_src_type_nir_tex_src_sampler_deref) {
            Some(s) => {
                let (_, _, kind) = self.descriptor(s, Part::Texture)?;
                let part = if kind == Kind::CombinedImageSampler {
                    Part::Sampler
                } else {
                    Part::Texture
                };
                let (sg, sb, _) = self.descriptor(s, part)?;
                self.resources.insert(
                    (sg, sb),
                    Resource::Sampler {
                        comparison: ti.is_shadow,
                    },
                );
                Some(format!("s_{sg}_{sb}"))
            }
            None => None,
        };
        // the coordinates, and the array layer apart
        let coord = find(nir_tex_src_type_nir_tex_src_coord);
        let cn = ti.coord_components;
        let integer = matches!(ti.op, nir_texop_nir_texop_txf | nir_texop_nir_texop_txf_ms);
        let (coords, layer) = match coord {
            None => (String::new(), None),
            Some(c) => {
                let nm = name(c);
                let dn = unsafe { (*c).num_components } as u32;
                let pick = |from: u32, k: u32| -> String {
                    if dn == 1 {
                        nm.clone()
                    } else {
                        format!(
                            "{nm}.{}",
                            (from..from + k)
                                .map(|i| SWIZZLE[i as usize])
                                .collect::<String>()
                        )
                    }
                };
                let spatial = if ti.is_array { cn - 1 } else { cn };
                let cast = if integer { "i32" } else { "f32" };
                let coords = format!("bitcast<{}>({})", vec(spatial, cast), pick(0, spatial));
                let layer = ti.is_array.then(|| {
                    if integer {
                        format!("bitcast<i32>({})", pick(cn - 1, 1))
                    } else {
                        format!("i32(round(bitcast<f32>({})))", pick(cn - 1, 1))
                    }
                });
                (coords, layer)
            }
        };
        let f32_of = |ty: nir_tex_src_type| find(ty).map(|d| format!("bitcast<f32>({})", name(d)));
        let i32_of = |ty: nir_tex_src_type| find(ty).map(|d| format!("bitcast<i32>({})", name(d)));
        let offset = match find(nir_tex_src_type_nir_tex_src_offset) {
            None => None,
            Some(d) => {
                let k = unsafe { (*d).num_components } as usize;
                let parts: Option<Vec<String>> = (0..k)
                    .map(|c| nir::const_u32(d, c).map(|v| format!("{}", v as i32)))
                    .collect();
                Some(format!(
                    "vec{k}<i32>({})",
                    parts
                        .ok_or("a texture offset that is not constant")?
                        .join(", ")
                ))
            }
        };
        let mut args = alloc::vec![tex.clone()];
        let with_sampler = |args: &mut Vec<String>| -> Result<(), String> {
            args.push(
                sampler
                    .clone()
                    .ok_or("a sampling instruction without a sampler")?,
            );
            Ok(())
        };
        let push_coords = |args: &mut Vec<String>| {
            args.push(coords.clone());
            if let Some(l) = &layer {
                args.push(l.clone());
            }
        };
        let call = match ti.op {
            nir_texop_nir_texop_tex
            | nir_texop_nir_texop_txb
            | nir_texop_nir_texop_txl
            | nir_texop_nir_texop_txd => {
                with_sampler(&mut args)?;
                push_coords(&mut args);
                let func = match (ti.op, ti.is_shadow) {
                    (nir_texop_nir_texop_tex, false) => "textureSample",
                    (nir_texop_nir_texop_tex, true) => "textureSampleCompare",
                    (nir_texop_nir_texop_txb, false) => "textureSampleBias",
                    (nir_texop_nir_texop_txl, false) => "textureSampleLevel",
                    (nir_texop_nir_texop_txl, true) => "textureSampleCompareLevel",
                    (nir_texop_nir_texop_txd, false) => "textureSampleGrad",
                    (op, _) => {
                        return Err(format!(
                            "the texture operation {op} with a depth comparison"
                        ));
                    }
                };
                if ti.is_shadow {
                    args.push(
                        f32_of(nir_tex_src_type_nir_tex_src_comparator)
                            .ok_or("a comparison without its reference")?,
                    );
                }
                match ti.op {
                    nir_texop_nir_texop_txb => {
                        args.push(f32_of(nir_tex_src_type_nir_tex_src_bias).ok_or("a bias")?)
                    }
                    nir_texop_nir_texop_txl if !ti.is_shadow => {
                        args.push(f32_of(nir_tex_src_type_nir_tex_src_lod).unwrap_or("0.0".into()))
                    }
                    nir_texop_nir_texop_txd => {
                        let k = if dim == Dim::D3 || dim == Dim::Cube || dim == Dim::CubeArray {
                            3
                        } else {
                            2
                        };
                        for ty in [
                            nir_tex_src_type_nir_tex_src_ddx,
                            nir_tex_src_type_nir_tex_src_ddy,
                        ] {
                            let d = find(ty).ok_or("a gradient")?;
                            args.push(format!("bitcast<{}>({})", vec(k, "f32"), name(d)));
                        }
                    }
                    _ => {}
                }
                if let Some(o) = &offset {
                    args.push(o.clone());
                }
                format!("{func}({})", args.join(", "))
            }
            nir_texop_nir_texop_txf | nir_texop_nir_texop_txf_ms => {
                push_coords(&mut args);
                if multisampled {
                    args.push(i32_of(nir_tex_src_type_nir_tex_src_ms_index).unwrap_or("0".into()));
                } else if dim != Dim::D1 || true {
                    args.push(i32_of(nir_tex_src_type_nir_tex_src_lod).unwrap_or("0".into()));
                }
                format!("textureLoad({})", args.join(", "))
            }
            nir_texop_nir_texop_txs => {
                let lod = i32_of(nir_tex_src_type_nir_tex_src_lod).unwrap_or("0".into());
                let dims = if multisampled {
                    format!("textureDimensions({tex})")
                } else {
                    format!("textureDimensions({tex}, {lod})")
                };
                let e = match dim {
                    Dim::D2Array | Dim::CubeArray => {
                        format!("vec3<u32>({dims}, textureNumLayers({tex}))")
                    }
                    _ => dims,
                };
                return self.set(&ti.def, &e);
            }
            nir_texop_nir_texop_query_levels => {
                return self.set(&ti.def, &format!("textureNumLevels({tex})"));
            }
            nir_texop_nir_texop_texture_samples => {
                return self.set(&ti.def, &format!("textureNumSamples({tex})"));
            }
            nir_texop_nir_texop_tg4 => {
                let component = ti.component();
                let mut a = Vec::new();
                if !ti.is_shadow {
                    a.push(format!("{component}"));
                }
                a.push(tex.clone());
                a.push(sampler.clone().ok_or("a gather without a sampler")?);
                a.push(coords.clone());
                if let Some(l) = &layer {
                    a.push(l.clone());
                }
                if ti.is_shadow {
                    a.push(
                        f32_of(nir_tex_src_type_nir_tex_src_comparator)
                            .ok_or("a comparison without its reference")?,
                    );
                }
                if let Some(o) = &offset {
                    a.push(o.clone());
                }
                format!(
                    "{}({})",
                    if ti.is_shadow {
                        "textureGatherCompare"
                    } else {
                        "textureGather"
                    },
                    a.join(", ")
                )
            }
            op => return Err(format!("the texture operation {op}")),
        };
        // the result as words: a comparison gives one value
        let n = ti.def.num_components as u32;
        let scalar = ti.is_shadow && ti.op != nir_texop_nir_texop_tg4;
        let e = if scalar {
            let v = format!("bitcast<u32>({call})");
            if n == 1 {
                v
            } else {
                format!("{}({v})", vec(n, "u32"))
            }
        } else if n == 4 {
            format!("bitcast<vec4<u32>>({call})")
        } else {
            format!(
                "bitcast<{}>(({call}).{})",
                vec(n, "u32"),
                (0..n as usize).map(|i| SWIZZLE[i]).collect::<String>()
            )
        };
        self.set(&ti.def, &e)
    }
}
