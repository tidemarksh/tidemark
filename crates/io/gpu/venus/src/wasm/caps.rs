//! The Venus capability set (vkr's), filled into the link.

extern crate alloc;

use alloc::vec;

use tm_gpu_link::{Capset, Local};
use tm_vkr_sys as vkr;

/// The capability set's id (`VIRTIO_GPU_CAPSET_VENUS`) and version.
const VENUS: u32 = 4;

pub fn fill(link: &Local) -> Result<(), &'static str> {
    let size = unsafe { vkr::vkr_get_capset(core::ptr::null_mut(), 0) };
    let mut bytes = vec![0u8; size];
    unsafe { vkr::vkr_get_capset(bytes.as_mut_ptr() as *mut core::ffi::c_void, 0) };
    let set = Capset {
        id: VENUS,
        version: 0,
        bytes: &bytes,
    };
    if tm_gpu_link::fill_capsets(link, &[set]) {
        Ok(())
    } else {
        Err("the capability set does not fit")
    }
}
