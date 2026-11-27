//! Buffers: each a WebGPU buffer made with it (every use WebGPU has for it). Bound to host visible memory, it has its
//! bytes there, in the guest's memory (the bytes the guest reads and writes): sent to the GPU when a submission uses
//! it, read back when the GPU writes it (`submit`).

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::chain;
use super::memory::Memory;
use super::webgpu;

#[repr(C)]
pub struct Buffer {
    pub vk: vk_buffer,
    pub gpu: WGPUBuffer,
    /// the WebGPU buffer's size (the Vulkan size rounded up to 4)
    pub gpu_size: u64,
    /// where its bytes are in the guest's memory, if bound to host visible memory (0: not)
    pub place: u64,
    /// read backs of it still to come (the GPU's bytes are newer: not sent again until they are back)
    pub pending: u32,
}

/// What every buffer is aligned to in memory (the largest of WebGPU's offset alignments).
pub const ALIGNMENT: u64 = 256;

pub fn from(handle: VkBuffer) -> *mut Buffer {
    handle as usize as *mut Buffer
}

pub unsafe extern "C" fn create(
    device: VkDevice,
    info: *const VkBufferCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkBuffer,
) -> VkResult {
    unsafe {
        let b = vk_buffer_create(device as *mut vk_device, info, alloc, size_of::<Buffer>())
            as *mut Buffer;
        if b.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        let u = (*info).usage;
        let mut usage = webgpu::COPY_SRC | webgpu::COPY_DST;
        let has = |bit: u32| u & bit != 0;
        if has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_VERTEX_BUFFER_BIT) {
            usage |= WGPUBufferUsage_Vertex;
        }
        if has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_INDEX_BUFFER_BIT) {
            usage |= WGPUBufferUsage_Index;
        }
        if has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT) {
            usage |= WGPUBufferUsage_Uniform;
        }
        if has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_STORAGE_BUFFER_BIT)
            || has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT)
            || has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT)
        {
            usage |= WGPUBufferUsage_Storage;
        }
        if has(VkBufferUsageFlagBits_VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT) {
            usage |= WGPUBufferUsage_Indirect;
        }
        (*b).gpu_size = (*info).size.max(4).next_multiple_of(4);
        (*b).gpu = webgpu::buffer((*b).gpu_size, usage);
        (*b).place = 0;
        (*b).pending = 0;
        if (*b).gpu.is_null() {
            vk_buffer_destroy(device as *mut vk_device, alloc, &mut (*b).vk);
            return VkResult_VK_ERROR_OUT_OF_DEVICE_MEMORY;
        }
        *out = b as usize as VkBuffer;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(
    device: VkDevice,
    handle: VkBuffer,
    alloc: *const VkAllocationCallbacks,
) {
    let b = from(handle);
    if b.is_null() {
        return;
    }
    unsafe {
        wgpuBufferDestroy((*b).gpu);
        wgpuBufferRelease((*b).gpu);
        vk_buffer_destroy(device as *mut vk_device, alloc, &mut (*b).vk);
    }
}

/// The memory a buffer of `size` bytes needs, into `reqs` (and a dedicated allocation is never needed).
pub unsafe fn requirements(size: u64, reqs: *mut VkMemoryRequirements2) {
    unsafe {
        (*reqs).memoryRequirements = VkMemoryRequirements {
            size: size.max(4).next_multiple_of(4),
            alignment: ALIGNMENT,
            memoryTypeBits: 0b11,
        };
        if let Some(d) = chain::find(
            (*reqs).pNext,
            VkStructureType_VK_STRUCTURE_TYPE_MEMORY_DEDICATED_REQUIREMENTS,
        ) {
            let d = d as *mut VkMemoryDedicatedRequirements;
            (*d).prefersDedicatedAllocation = 0;
            (*d).requiresDedicatedAllocation = 0;
        }
    }
}

pub unsafe extern "C" fn memory_requirements(
    _device: VkDevice,
    info: *const VkBufferMemoryRequirementsInfo2,
    reqs: *mut VkMemoryRequirements2,
) {
    unsafe { requirements((*from((*info).buffer)).vk.size, reqs) }
}

pub unsafe extern "C" fn device_memory_requirements(
    _device: VkDevice,
    info: *const VkDeviceBufferMemoryRequirements,
    reqs: *mut VkMemoryRequirements2,
) {
    unsafe { requirements((*(*info).pCreateInfo).size, reqs) }
}

pub unsafe extern "C" fn bind(
    _device: VkDevice,
    count: u32,
    infos: *const VkBindBufferMemoryInfo,
) -> VkResult {
    let infos = unsafe { core::slice::from_raw_parts(infos, count as usize) };
    for i in infos {
        unsafe {
            let b = from(i.buffer);
            let m = i.memory as usize as *mut Memory;
            (*b).place = if super::memory::host_visible(m) {
                (*m).place + i.memoryOffset
            } else {
                0
            };
        }
    }
    VkResult_VK_SUCCESS
}
