//! Device memory. Host visible memory is the pool's (`tm_gpu_rt::pool`: in the guest's memory, in the store of guest
//! memory, which the device places at the guest's BAR as RAM where the guest maps it), zeroed, in whole pages, and
//! exported as an opaque fd (one of the module's memory descriptors, naming it: vkr hands it to its caller, who maps it
//! for the guest). Its bytes are the guest's to read and write; this driver only sends them to the GPU and reads them
//! back, through the page (`queue.rs`'s functions take their place in the guest's memory: design/memory-ja.md 0.2), so
//! it is not mapped here. Without a pool there is no host visible memory. Device-local memory has no bytes here: what
//! is bound to it lives in WebGPU only.

use core::ffi::c_void;

use tm_gpu_rt::fds::{self, Place};

use super::chain;
use tm_mesa_sys::*;

#[repr(C)]
pub struct Memory {
    pub vk: vk_device_memory,
    /// where its bytes are in the guest's memory (host visible memory); 0: none
    pub place: u64,
    /// imported: the memory is its exporter's
    pub imported: bool,
}

/// Host visible memory is taken in pages (what the guest maps is placed page by page).
const PAGE: u64 = tm_gpu_rt::pool::PAGE;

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
            // (only memory in the guest's memory: the pool's)
            let Some((fd, (Place::Guest(at), size))) = place else {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
            };
            if (size as u64) < (*mem).vk.size {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
            }
            fds::close(fd);
            (*mem).place = at;
            (*mem).imported = true;
            *out = mem as usize as VkDeviceMemory;
            return VkResult_VK_SUCCESS;
        }
        (*mem).place = 0;
        if (*mem).vk.memory_type_index == super::physical::HOST_TYPE {
            let size = (*mem).vk.size.max(1).next_multiple_of(PAGE);
            let Some(at) = tm_gpu_rt::pool::take(size) else {
                vk_device_memory_destroy(device, alloc, &mut (*mem).vk);
                return VkResult_VK_ERROR_OUT_OF_DEVICE_MEMORY;
            };
            (*mem).place = at;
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
        if !(*mem).imported && (*mem).place != 0 {
            fds::forget(Place::Guest((*mem).place));
            tm_gpu_rt::pool::give((*mem).place);
        }
        vk_device_memory_destroy(device as *mut vk_device, alloc, &mut (*mem).vk);
    }
}

/// (Host visible memory is in the guest's memory, which this module cannot point into: it is never mapped here. vkr
/// does not map memory for the guest either: the guest maps a blob of it.)
pub unsafe extern "C" fn map(
    _device: VkDevice,
    _info: *const VkMemoryMapInfoKHR,
    _out: *mut *mut c_void,
) -> VkResult {
    VkResult_VK_ERROR_MEMORY_MAP_FAILED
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
            (*mem).vk.size
        } else {
            (*mem).vk.size.max(1).next_multiple_of(PAGE)
        };
        if (*mem).place == 0 {
            return VkResult_VK_ERROR_INVALID_EXTERNAL_HANDLE;
        }
        *out = fds::name(Place::Guest((*mem).place), size as usize);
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
