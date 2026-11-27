//! Reading NIR: its lists, the instruction of a value, an intrinsic's indices, names of operations.

use core::ffi::CStr;

use tm_mesa_sys::*;

/// The nodes of an `exec_list`, as pointers to the structures they start.
pub fn list<T>(l: *const exec_list) -> impl Iterator<Item = *mut T> {
    // SAFETY: a list NIR keeps: the head sentinel's next is the first node, the tail sentinel's next is null
    let mut n = unsafe { (*l).head_sentinel.next };
    core::iter::from_fn(move || unsafe {
        if n.is_null() || (*n).next.is_null() {
            return None;
        }
        let here = n;
        n = (*n).next;
        Some(here as *mut T)
    })
}

/// The instruction a value is the result of.
pub fn def_instr(def: *const nir_def) -> *mut nir_instr {
    (def as usize - core::mem::offset_of!(nir_undef_instr, def)) as *mut nir_instr
}

/// The constant instruction a value comes from, if it is one.
pub fn as_const(def: *const nir_def) -> Option<*mut nir_load_const_instr> {
    let i = def_instr(def);
    (unsafe { (*i).type_ } == nir_instr_type_nir_instr_type_load_const)
        .then_some(i as *mut nir_load_const_instr)
}

/// A value's constant component `c` as a 32-bit word, if it is constant.
pub fn const_u32(def: *const nir_def, c: usize) -> Option<u32> {
    let k = as_const(def)?;
    unsafe {
        let v = *(*k).value.as_ptr().add(c);
        Some(match (*def).bit_size {
            1 => v.b as u32,
            8 => v.u8_ as u32,
            16 => v.u16_ as u32,
            _ => v.u32_,
        })
    }
}

/// An intrinsic's index `which` (NIR_INTRINSIC_*), if it has it.
pub fn index(intr: *const nir_intrinsic_instr, which: nir_intrinsic_index_flag) -> Option<i32> {
    unsafe {
        let info = &nir_intrinsic_infos[(*intr).intrinsic as usize];
        let slot = info.index_map[which as usize];
        (slot > 0).then(|| (*intr).const_index[slot as usize - 1])
    }
}

/// An intrinsic's sources.
pub fn intrinsic_src(intr: *const nir_intrinsic_instr, k: usize) -> *mut nir_def {
    unsafe { (*(*intr).src.as_ptr().add(k)).ssa }
}

pub fn intrinsic_name(intr: *const nir_intrinsic_instr) -> &'static str {
    unsafe {
        CStr::from_ptr(nir_intrinsic_infos[(*intr).intrinsic as usize].name)
            .to_str()
            .unwrap_or("?")
    }
}

pub fn op_info(op: nir_op) -> &'static nir_op_info {
    unsafe { &nir_op_infos[op as usize] }
}

pub fn op_name(op: nir_op) -> &'static str {
    unsafe { CStr::from_ptr(op_info(op).name).to_str().unwrap_or("?") }
}

/// An ALU instruction's source `k`.
pub fn alu_src(alu: *const nir_alu_instr, k: usize) -> &'static nir_alu_src {
    unsafe { &*(*alu).src.as_ptr().add(k) }
}

/// The variable at the root of a deref chain, and the array index of the deref of it (constant, or the value).
pub fn deref_var(def: *const nir_def) -> Option<(*mut nir_variable, Option<*mut nir_def>)> {
    let i = def_instr(def);
    unsafe {
        if (*i).type_ != nir_instr_type_nir_instr_type_deref {
            return None;
        }
        let d = i as *mut nir_deref_instr;
        match (*d).deref_type {
            nir_deref_type_nir_deref_type_var => Some(((*d).__bindgen_anon_1.var, None)),
            nir_deref_type_nir_deref_type_array => {
                let parent = (*d).__bindgen_anon_1.parent.ssa;
                let (var, _) = deref_var(parent)?;
                Some((var, Some((*d).__bindgen_anon_2.arr.index.ssa)))
            }
            _ => None,
        }
    }
}

/// A shader's entry point's body.
pub fn entry(shader: *mut nir_shader) -> Option<*mut nir_function_impl> {
    unsafe {
        list::<nir_function>(&(*shader).functions)
            .find(|f| (**f).is_entrypoint && !(**f).impl_.is_null())
            .map(|f| (*f).impl_)
    }
}
