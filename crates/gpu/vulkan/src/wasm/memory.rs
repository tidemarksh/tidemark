//! Device memory: in the module's memory (page-aligned, zeroed), mapped where it is, and exported as an opaque fd (one of
//! the module's memory descriptors, naming it: vkr hands it to its caller, who maps it for the guest).

use core::ffi::c_void;

use tm_gpu_rt::fds;
use tm_mesa_sys::*;

#[repr(C)]
pub struct Memory {
    pub vk: vk_device_memory,
    pub data: *mut u8,
}

const PAGE: usize = 65536;

unsafe extern "C" {
    fn aligned_alloc(align: usize, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

/// Whether `m` is of the host visible type.
pub fn host_visible(m: *mut Memory) -> bool {
    !m.is_null() && unsafe { (*m).vk.memory_type_index } == super::physical::HOST_TYPE
}

fn memory(handle: VkDeviceMemory) -> *mut Memory {
    handle as usize as *mut Memory
}

pub unsafe extern "C" fn allocate(
    device: VkDevice,
    info: *const VkMemoryAllocateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkDeviceMemory,
) -> VkResult {
    unsafe {
        let device = device as *mut vk_device;
        let mem = vk_device_memory_create(device, info, alloc, core::mem::size_of::<Memory>())
            as *mut Memory;
        if mem.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        // (importing memory comes later)
        if (*mem).vk.import_handle_type != 0 {
            vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
            return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
        }
        let size = ((*mem).vk.size as usize).max(1).next_multiple_of(PAGE);
        let data = aligned_alloc(PAGE, size) as *mut u8;
        if data.is_null() {
            vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
            return VkResult_VK_ERROR_OUT_OF_DEVICE_MEMORY;
        }
        core::ptr::write_bytes(data, 0, size);
        (*mem).data = data;
        *out = mem as usize as VkDeviceMemory;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn free_memory(
    device: VkDevice,
    handle: VkDeviceMemory,
    alloc: *const VkAllocationCallbacks,
) {
    let mem = memory(handle);
    if mem.is_null() {
        return;
    }
    unsafe {
        fds::forget((*mem).data as usize);
        free((*mem).data as *mut c_void);
        vk_device_memory_destroy(device as *mut vk_device, alloc, &mut (*mem).vk);
    }
}

pub unsafe extern "C" fn map(
    _device: VkDevice,
    info: *const VkMemoryMapInfoKHR,
    out: *mut *mut c_void,
) -> VkResult {
    unsafe {
        let mem = memory((*info).memory);
        *out = (*mem).data.add((*info).offset as usize) as *mut c_void;
    }
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn unmap(_device: VkDevice, _info: *const VkMemoryUnmapInfoKHR) -> VkResult {
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn fd(
    _device: VkDevice,
    info: *const VkMemoryGetFdInfoKHR,
    out: *mut i32,
) -> VkResult {
    unsafe {
        let opaque =
            VkExternalMemoryHandleTypeFlagBits_VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
        if (*info).handleType != opaque {
            return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
        }
        let mem = memory((*info).memory);
        *out = fds::name((*mem).data as usize, (*mem).vk.size as usize);
    }
    VkResult_VK_SUCCESS
}
