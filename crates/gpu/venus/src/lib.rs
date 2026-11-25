//! The guest Vulkan renderer, for the machine tab's GPU worker (`packages/runtime/src/vm/venus.ts`): virglrenderer's
//! Venus renderer (vkr, `third_party/virglrenderer`) on this repository's Vulkan driver over the browser's WebGPU
//! (`tm-gpu-vulkan`), in memory of its own, run from the link the virtio GPU fills (`tm_gpu_link`, at
//! `VENUS_LINK_BASE`). The worker drives it as it drives the OpenGL renderer: a turn whenever the device rings, or soon
//! while vkr's threads are busy.
//!
//! vkr expects threads (a thread per command ring, per queue, the guest's command stream on another); here each is a
//! fiber of the one thread (`fibers`), switched where vkr waits. What vkr shares as file descriptors is the module's
//! memory (`tm_gpu_rt::fds`, `libc`). Where each part is, and why: `design/gpu-ja.md`, section 10.
//!
//! Built for wasm only; elsewhere it is empty.
#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(target_arch = "wasm32")]
mod wasm;
