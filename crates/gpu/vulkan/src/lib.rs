//! A Vulkan driver on WebGPU, for the guest Vulkan renderer (vkr calls it as its host driver, by `vkGetInstanceProcAddr`).
//! It is built on Mesa's Vulkan runtime: each of its objects starts with the runtime's (`#[repr(C)]`), its dispatch
//! tables are its own entry points, then the runtime's common ones. The browser's WebGPU device is the one the GPU worker
//! gave the module (`emscripten_webgpu_get_device`).
//!
//! What it does so far: the instance, one physical device (described from WebGPU's limits), the device and its queue,
//! memory (in the module's memory, exportable as an opaque fd: `tm_gpu_rt::fds`), and syncs on the processor. Drawing
//! comes next.
//!
//! Built for wasm only; elsewhere it is empty.
#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(target_arch = "wasm32")]
mod wasm;
