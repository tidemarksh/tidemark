//! Vulkan's chains of extension structures (`pNext`).

use core::ffi::c_void;

use tm_mesa_sys::*;

/// The structure of type `ty` in the chain starting at `next`, if any.
pub fn find(next: *const c_void, ty: VkStructureType) -> Option<*mut VkBaseOutStructure> {
    let mut p = next as *mut VkBaseOutStructure;
    while !p.is_null() {
        // SAFETY: a Vulkan chain: each structure starts with its type and the next one
        unsafe {
            if (*p).sType == ty {
                return Some(p);
            }
            p = (*p).pNext;
        }
    }
    None
}
