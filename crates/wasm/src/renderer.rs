//! The Vulkan renderer's memory, as the virtio GPU reaches it from this module: the page made it (a shared memory of
//! its own, the renderer's module's in the GPU worker) and lends it to every thread of the machine through the host's
//! imports.

use tm_devices::virtio::gpu::RendererMemory;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// whether the page lent the machine the Vulkan renderer's memory
    fn host_renderer() -> u32;
    /// copy `len` bytes at `addr` of the renderer's memory to `ptr` of this module's
    fn host_renderer_read(addr: u32, ptr: *mut u8, len: usize);
    /// copy `len` bytes at `ptr` of this module's to `addr` of the renderer's memory
    fn host_renderer_write(addr: u32, ptr: *const u8, len: usize);
    /// an aligned word of the renderer's memory (Atomics.load)
    fn host_renderer_load(addr: u32) -> u32;
    /// (Atomics.store)
    fn host_renderer_store(addr: u32, v: u32);
    /// the word plus one, and its waiters woken (Atomics.add, Atomics.notify)
    fn host_renderer_ring(addr: u32);
}

pub struct HostRenderer;

impl HostRenderer {
    /// The renderer's memory, if the page lent it.
    pub fn lent() -> Option<HostRenderer> {
        (unsafe { host_renderer() } != 0).then_some(HostRenderer)
    }
}

impl RendererMemory for HostRenderer {
    fn read(&self, addr: u32, out: &mut [u8]) {
        unsafe { host_renderer_read(addr, out.as_mut_ptr(), out.len()) }
    }
    fn write(&self, addr: u32, data: &[u8]) {
        unsafe { host_renderer_write(addr, data.as_ptr(), data.len()) }
    }
    fn load(&self, addr: u32) -> u32 {
        unsafe { host_renderer_load(addr) }
    }
    fn store(&self, addr: u32, v: u32) {
        unsafe { host_renderer_store(addr, v) }
    }
    fn ring(&self, addr: u32) {
        unsafe { host_renderer_ring(addr) }
    }
}
