//! WebGPU's calls that take bytes, for bytes in host visible memory: they are in the guest's memory (the pool:
//! design/memory-ja.md 0.2), which this module cannot point into, so the page hands WebGPU a view of the guest's memory
//! there (`crates/gpu/venus/library.js`). A place is a u64, given to the page as two halves.

use tm_webgpu_sys::*;

unsafe extern "C" {
    fn tm_gpu_vk_write_buffer(
        queue: WGPUQueue,
        buffer: WGPUBuffer,
        at_lo: u32,
        at_hi: u32,
        size: usize,
    );
    fn tm_gpu_vk_write_texture(
        queue: WGPUQueue,
        dst: *const WGPUTexelCopyTextureInfo,
        at_lo: u32,
        at_hi: u32,
        len: usize,
        layout: *const WGPUTexelCopyBufferLayout,
        size: *const WGPUExtent3D,
    );
    fn tm_gpu_vk_read_mapped(
        buffer: WGPUBuffer,
        offset: u32,
        at_lo: u32,
        at_hi: u32,
        len: usize,
    ) -> u32;
}

/// `size` bytes from `at` in the guest's memory to the start of `buffer`, on the queue.
pub fn write_buffer(queue: WGPUQueue, buffer: WGPUBuffer, at: u64, size: usize) {
    unsafe { tm_gpu_vk_write_buffer(queue, buffer, at as u32, (at >> 32) as u32, size) }
}

/// Texels from `at` in the guest's memory (`len` bytes, laid out as `layout` says) to `dst`, on the queue.
pub fn write_texture(
    queue: WGPUQueue,
    dst: &WGPUTexelCopyTextureInfo,
    at: u64,
    len: usize,
    layout: &WGPUTexelCopyBufferLayout,
    size: &WGPUExtent3D,
) {
    unsafe { tm_gpu_vk_write_texture(queue, dst, at as u32, (at >> 32) as u32, len, layout, size) }
}

/// `len` bytes (a multiple of 4) at `offset` (a multiple of 8) of the mapped `buffer` to `at` in the guest's memory.
/// False: WebGPU refused.
pub fn read_mapped(buffer: WGPUBuffer, offset: u64, at: u64, len: usize) -> bool {
    unsafe { tm_gpu_vk_read_mapped(buffer, offset as u32, at as u32, (at >> 32) as u32, len) != 0 }
}
