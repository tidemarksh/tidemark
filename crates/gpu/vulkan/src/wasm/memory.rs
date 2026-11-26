//! Device memory. Host visible memory is the pool's (`tm_gpu_rt::pool`: in the store of guest memory, which the device
//! places at the guest's BAR as RAM where the guest maps it), zeroed, in whole pages; it is mapped where it is, and
//! exported as an opaque fd (one of the module's memory descriptors, naming it: vkr hands it to its caller, who maps it
//! for the guest). Device-local memory has no bytes here: what is bound to it lives in WebGPU only.

use core::ffi::c_void;

use tm_gpu_rt::fds;

use super::chain;
use tm_mesa_sys::*;

#[repr(C)]
pub struct Memory {
    pub vk: vk_device_memory,
    pub data: *mut u8,
    /// imported: the memory is its exporter's
    pub imported: bool,
}

/// Host visible memory is taken in pages (what the guest maps is placed page by page). Without a pool (the driver run on
/// its own) it comes from the heap.
const PAGE: usize = tm_gpu_rt::pool::PAGE;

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
        // imported: where the descriptor's memory is (the descriptor is ours to close)
        if (*mem).vk.import_handle_type != 0 {
            let import = chain::find(
                (*info).pNext,
                VkStructureType_VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
            )
            .map(|p| p as *const VkImportMemoryFdInfoKHR);
            let place = import.and_then(|i| fds::place((*i).fd).map(|p| ((*i).fd, p)));
            let Some((fd, (addr, size))) = place else {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
            };
            if (size as u64) < (*mem).vk.size {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
            }
            fds::close(fd);
            (*mem).data = addr as *mut u8;
            (*mem).imported = true;
            *out = mem as usize as VkDeviceMemory;
            return VkResult_VK_SUCCESS;
        }
        (*mem).data = core::ptr::null_mut();
        if (*mem).vk.memory_type_index == super::physical::HOST_TYPE {
            let size = ((*mem).vk.size as usize).max(1).next_multiple_of(PAGE);
            let data = if tm_gpu_rt::pool::size() > 0 {
                tm_gpu_rt::pool::take(size).map_or(core::ptr::null_mut(), |at| at as *mut u8)
            } else {
                let p = aligned_alloc(PAGE, size) as *mut u8;
                if !p.is_null() {
                    core::ptr::write_bytes(p, 0, size);
                }
                p
            };
            if data.is_null() {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_OUT_OF_DEVICE_MEMORY;
            }
            (*mem).data = data;
        }
        (*mem).imported = false;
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
        if !(*mem).imported && !(*mem).data.is_null() {
            fds::forget((*mem).data as usize);
            if !tm_gpu_rt::pool::give((*mem).data as usize) {
                free((*mem).data as *mut c_void);
            }
        }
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
        if (*info).handleType & EXTERNAL == 0 {
            return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
        }
        let mem = memory((*info).memory);
        // (its size as allocated, in whole pages: what a guest's blob of it, page-sized, needs)
        let size = if (*mem).imported {
            (*mem).vk.size as usize
        } else {
            ((*mem).vk.size as usize).max(1).next_multiple_of(PAGE)
        };
        *out = fds::name((*mem).data as usize, size);
    }
    VkResult_VK_SUCCESS
}

/// The handle types memory goes out and comes in as: both are the module's memory descriptors.
pub const EXTERNAL: u32 =
    VkExternalMemoryHandleTypeFlagBits_VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT
        | VkExternalMemoryHandleTypeFlagBits_VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;

/// The memory types a descriptor can be imported as (the host visible one).
pub unsafe extern "C" fn fd_properties(
    _device: VkDevice,
    handle_type: VkExternalMemoryHandleTypeFlagBits,
    fd: i32,
    props: *mut VkMemoryFdPropertiesKHR,
) -> VkResult {
    if handle_type & EXTERNAL == 0 || fds::place(fd).is_none() {
        return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
    }
    unsafe { (*props).memoryTypeBits = 1 << super::physical::HOST_TYPE };
    VkResult_VK_SUCCESS
}
