//! Whether the machine offers the guest's Vulkan: the page says so (a 3D screen, and a browser with WebGPU). The
//! Vulkan renderer then runs in the GPU worker on this module's memory, as the OpenGL renderer does
//! (design/memory-ja.md).

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// 1 if the page offers the guest's Vulkan
    fn host_vulkan() -> u32;
}

/// The page offers the guest's Vulkan.
pub fn offered() -> bool {
    unsafe { host_vulkan() != 0 }
}
