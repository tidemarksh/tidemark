//! NIR made ready for writing as WGSL, by Mesa's own passes: inputs and outputs as intrinsics with slots, buffers as
//! loads and stores at byte offsets of a binding, arrays indexed by values in scratch memory (a private array), 16-bit
//! values as 32-bit ones, continue constructs in the loops' bodies, phis as registers, values numbered.

use tm_mesa_sys::*;

use super::nir;

unsafe extern "C" fn type_size(t: *const glsl_type, _bindless: bool) -> u32 {
    unsafe { glsl_count_vec4_slots(t, false, false) as u32 }
}

unsafe extern "C" fn bit_size_32(instr: *const nir_instr, _data: *mut core::ffi::c_void) -> u32 {
    unsafe {
        if (*instr).type_ != nir_instr_type_nir_instr_type_alu {
            return 0;
        }
        let alu = instr as *const nir_alu_instr;
        let size = (*alu).def.bit_size;
        if size == 8 || size == 16 { 32 } else { 0 }
    }
}

unsafe extern "C" fn scratch_size(t: *const glsl_type, size: *mut u32, align: *mut u32) {
    unsafe {
        let words = glsl_count_dword_slots(t, false) as u32;
        *size = words * 4;
        *align = 4;
    }
}

/// The options NIR is made with for this compiler (what WGSL lacks is lowered).
pub fn options() -> nir_shader_compiler_options {
    let mut o: nir_shader_compiler_options = unsafe { core::mem::zeroed() };
    o.lower_fdph = true;
    o.lower_fmod = true;
    o.lower_flrp16 = true;
    o.lower_flrp32 = true;
    o.lower_flrp64 = true;
    o.lower_scmp = true;
    o.lower_isign = true;
    o.lower_iabs = true;
    o.lower_uadd_carry = true;
    o.lower_usub_borrow = true;
    o.lower_mul_high = true;
    o.lower_hadd = true;
    o.lower_uadd_sat = true;
    o.lower_usub_sat = true;
    o.lower_iadd_sat = true;
    o.lower_extract_byte = true;
    o.lower_extract_word = true;
    o.lower_insert_byte = true;
    o.lower_insert_word = true;
    o.lower_pack_64_2x32_split = true;
    o.lower_unpack_64_2x32_split = true;
    o.lower_pack_32_2x16_split = true;
    o.lower_unpack_32_2x16_split = true;
    o.lower_bitfield_extract8 = true;
    o.lower_bitfield_extract16 = true;
    o.lower_device_index_to_zero = true;
    o.has_fsub = true;
    o.has_isub = true;
    o.max_unroll_iterations = 32;
    o.lower_int64_options = !0;
    o.lower_doubles_options = !0;
    o
}

/// Make `s` ready.
pub fn prepare(s: *mut nir_shader) {
    unsafe {
        nir_lower_global_vars_to_local(s);
        nir_split_var_copies(s);
        nir_lower_var_copies(s);
        nir_lower_vars_to_ssa(s);
        // arrays indexed by values: scratch memory
        nir_lower_vars_to_scratch(s, 0, Some(scratch_size), Some(scratch_size));
        nir_lower_vars_to_ssa(s);
        nir_lower_io(
            s,
            nir_variable_mode_nir_var_shader_in | nir_variable_mode_nir_var_shader_out,
            Some(type_size),
            0,
        );
        nir_lower_explicit_io(
            s,
            nir_variable_mode_nir_var_mem_ubo | nir_variable_mode_nir_var_mem_ssbo,
            nir_address_format_nir_address_format_32bit_index_offset,
        );
        nir_lower_explicit_io(
            s,
            nir_variable_mode_nir_var_mem_push_const,
            nir_address_format_nir_address_format_32bit_offset,
        );
        nir_lower_system_values(s);
        nir_lower_bit_size(s, Some(bit_size_32), core::ptr::null_mut());
        for _ in 0..8 {
            let mut progress = false;
            progress |= nir_opt_copy_prop(s);
            progress |= nir_opt_dce(s);
            progress |= nir_opt_cse(s);
            progress |= nir_opt_constant_folding(s);
            progress |= nir_opt_algebraic(s);
            progress |= nir_opt_dead_cf(s);
            progress |= nir_opt_if(s, 0);
            if !progress {
                break;
            }
        }
        nir_lower_continue_constructs(s);
        if let Some(entry) = nir::entry(s) {
            nir_convert_from_ssa(s, false, false);
            nir_opt_dce(s);
            nir_index_ssa_defs(entry);
        }
    }
}
