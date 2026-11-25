//! A stage's interface, read from NIR's variables before they are lowered: its inputs and outputs (location, base
//! type, interpolation), and its buffers' sizes and access.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tm_mesa_sys::*;

use super::emit::Base;
use super::nir;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Interp {
    Perspective,
    Linear,
    Flat,
}

#[derive(Clone, Copy, Debug)]
pub struct Io {
    /// NIR's slot (VARYING_SLOT_*, VERT_ATTRIB_*, FRAG_RESULT_*)
    pub slot: u32,
    pub base: Base,
    pub interp: Interp,
    pub centroid: bool,
    pub sample: bool,
}

#[derive(Default, Debug)]
pub struct Interface {
    pub inputs: Vec<Io>,
    pub outputs: Vec<Io>,
    /// uniform buffers' sizes in bytes, by (set, binding)
    pub ubo_sizes: BTreeMap<(u32, u32), u32>,
    /// storage buffers: whether only read, by (set, binding)
    pub ssbo_read_only: BTreeMap<(u32, u32), bool>,
}

pub fn base_of(t: *const glsl_type) -> Base {
    let t = unsafe { glsl_without_array_or_matrix(t) };
    match unsafe { (*t).base_type() } {
        glsl_base_type_GLSL_TYPE_UINT
        | glsl_base_type_GLSL_TYPE_UINT16
        | glsl_base_type_GLSL_TYPE_UINT8
        | glsl_base_type_GLSL_TYPE_BOOL => Base::Uint,
        glsl_base_type_GLSL_TYPE_INT
        | glsl_base_type_GLSL_TYPE_INT16
        | glsl_base_type_GLSL_TYPE_INT8 => Base::Sint,
        _ => Base::Float,
    }
}

pub fn read(shader: *mut nir_shader) -> Interface {
    let mut i = Interface::default();
    for v in nir::list::<nir_variable>(unsafe { &(*shader).variables }) {
        let v = unsafe { &*v };
        let mode = v.data.mode();
        let io = || {
            let interp = match v.data.interpolation() {
                glsl_interp_mode_INTERP_MODE_FLAT => Interp::Flat,
                glsl_interp_mode_INTERP_MODE_NOPERSPECTIVE => Interp::Linear,
                _ => Interp::Perspective,
            };
            let base = base_of(v.type_);
            // (integers are never interpolated)
            let interp = if base == Base::Float {
                interp
            } else {
                Interp::Flat
            };
            Io {
                slot: v.data.location as u32,
                base,
                interp,
                centroid: v.data.centroid() != 0,
                sample: v.data.sample() != 0,
            }
        };
        if mode == nir_variable_mode_nir_var_shader_in {
            // (an array takes as many slots as it has elements)
            let n = unsafe { glsl_count_vec4_slots(v.type_, false, false) }.max(1) as u32;
            for k in 0..n {
                i.inputs.push(Io {
                    slot: io().slot + k,
                    ..io()
                });
            }
        } else if mode == nir_variable_mode_nir_var_shader_out {
            let n = unsafe { glsl_count_vec4_slots(v.type_, false, false) }.max(1) as u32;
            for k in 0..n {
                i.outputs.push(Io {
                    slot: io().slot + k,
                    ..io()
                });
            }
        } else if mode == nir_variable_mode_nir_var_mem_ubo {
            let size = unsafe { glsl_get_explicit_size(v.interface_type_or(v.type_), false) };
            let e = i
                .ubo_sizes
                .entry((v.data.descriptor_set, v.data.binding))
                .or_insert(0);
            *e = (*e).max(size);
        } else if mode == nir_variable_mode_nir_var_mem_ssbo {
            let read_only = v.data.access() & gl_access_qualifier_ACCESS_NON_WRITEABLE != 0;
            let e = i
                .ssbo_read_only
                .entry((v.data.descriptor_set, v.data.binding))
                .or_insert(true);
            *e &= read_only;
        }
    }
    i
}

trait InterfaceType {
    fn interface_type_or(&self, t: *const glsl_type) -> *const glsl_type;
}

impl InterfaceType for nir_variable {
    /// (a block's type: its interface type if it has one; an array of blocks: one block)
    fn interface_type_or(&self, t: *const glsl_type) -> *const glsl_type {
        let t = if self.interface_type.is_null() {
            t
        } else {
            self.interface_type
        };
        unsafe { glsl_without_array(t) }
    }
}
