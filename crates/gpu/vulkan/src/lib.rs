//! A Vulkan driver on WebGPU, for the guest Vulkan renderer (vkr calls it as its host driver, by `vkGetInstanceProcAddr`).
//! It is built on Mesa's Vulkan runtime: each of its objects starts with the runtime's (`#[repr(C)]`), its dispatch
//! tables are its own entry points, then the runtime's common ones. The browser's WebGPU device is the one the GPU worker
//! gave the module (`emscripten_webgpu_get_device`).
//!
//! What it does: one physical device (described from WebGPU's limits), memory (in the module's memory, going out and
//! coming in as an opaque fd or a dma-buf: `tm_gpu_rt::fds`), buffers and images (WebGPU's buffers and textures; host
//! visible bytes sent to the GPU and read back around each submission; a linear image, by its DRM modifier, as a
//! swapchain's is, keeps its pixels in its memory the same way), descriptors, render passes (as Mesa's dynamic
//! rendering), graphics pipelines (Mesa's shader objects: NIR translated to WGSL by `tm-gpu-wgsl`, WebGPU's pipelines
//! made at draw time), copies, clears and draws, recorded and replayed into WebGPU at each submission, and binary syncs
//! signaled when WebGPU's work is done (as sync files: signaled ones). Not yet: compute, push constants, queries,
//! events, timeline semaphores.
//!
//! Built for wasm only; elsewhere it is empty.
#![cfg_attr(target_family = "wasm", no_std)]

#[cfg(target_family = "wasm")]
mod wasm;
