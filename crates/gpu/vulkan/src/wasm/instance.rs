//! The instance (Vulkan 1.1, no instance extensions of its own: the runtime's common entry points do the rest).

extern crate alloc;

use alloc::alloc::{Layout, alloc_zeroed, dealloc};
use core::ffi::c_char;

use tm_mesa_sys::*;

use super::{entry, physical};

#[repr(C)]
pub struct Instance {
    pub vk: vk_instance,
}

/// The Vulkan version the driver offers (1.1: what vkr needs of its host driver).
pub const API_VERSION: u32 = (1 << 22) | (1 << 12);

/// The instance extensions it supports: none of its own.
static EXTENSIONS: vk_instance_extension_table = unsafe { core::mem::zeroed() };

/// A zeroed `T` from the global allocator.
pub fn zalloc<T>() -> *mut T {
    unsafe { alloc_zeroed(Layout::new::<T>()) as *mut T }
}

/// Free what `zalloc` made.
pub unsafe fn zfree<T>(p: *mut T) {
    unsafe { dealloc(p as *mut u8, Layout::new::<T>()) }
}

pub unsafe extern "C" fn create(
    info: *const VkInstanceCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkInstance,
) -> VkResult {
    unsafe {
        let alloc = if alloc.is_null() {
            vk_default_allocator()
        } else {
            alloc
        };
        let inst = zalloc::<Instance>();
        let mut dispatch: vk_instance_dispatch_table = core::mem::zeroed();
        vk_instance_dispatch_table_from_entrypoints(&mut dispatch, &entry::INSTANCE, true);
        vk_instance_dispatch_table_from_entrypoints(
            &mut dispatch,
            &vk_common_instance_entrypoints,
            false,
        );
        let r = vk_instance_init(&mut (*inst).vk, &EXTENSIONS, &dispatch, info, alloc);
        if r != VkResult_VK_SUCCESS {
            zfree(inst);
            return r;
        }
        (*inst).vk.physical_devices.enumerate = Some(physical::enumerate);
        (*inst).vk.physical_devices.destroy = Some(physical::destroy);
        *out = inst as VkInstance;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(instance: VkInstance, _alloc: *const VkAllocationCallbacks) {
    if instance.is_null() {
        return;
    }
    let inst = instance as *mut Instance;
    unsafe {
        vk_instance_finish(&mut (*inst).vk);
        zfree(inst);
    }
}

pub unsafe extern "C" fn version(out: *mut u32) -> VkResult {
    unsafe { *out = API_VERSION };
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn extensions(
    layer: *const c_char,
    count: *mut u32,
    props: *mut VkExtensionProperties,
) -> VkResult {
    if !layer.is_null() {
        return VkResult_VK_ERROR_LAYER_NOT_PRESENT;
    }
    unsafe { vk_enumerate_instance_extension_properties(&EXTENSIONS, count, props) }
}
