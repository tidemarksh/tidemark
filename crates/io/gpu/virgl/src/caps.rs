//! The capability sets the guest asks for (VIRGL and VIRGL2), filled into the link once virglrenderer runs.

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

use tm_gpu_link::{Capset, Local};
use tm_virglrenderer_sys as v;

pub fn fill(link: &Local) -> Result<(), String> {
    let mut sets: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    for id in [1u32, 2] {
        let (mut version, mut size) = (0u32, 0u32);
        unsafe { v::virgl_renderer_get_cap_set(id, &mut version, &mut size) };
        let mut bytes = vec![0u8; size as usize];
        unsafe { v::virgl_renderer_fill_caps(id, version, bytes.as_mut_ptr() as *mut c_void) };
        sets.push((id, version, bytes));
    }
    let capsets: Vec<Capset<'_>> = sets
        .iter()
        .map(|(id, version, bytes)| Capset {
            id: *id,
            version: *version,
            bytes,
        })
        .collect();
    if !tm_gpu_link::fill_capsets(link, &capsets) {
        return Err("the capability sets do not fit".into());
    }
    Ok(())
}
