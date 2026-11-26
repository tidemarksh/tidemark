//! The guest OpenGL renderer, for the machine tab's GPU worker (`packages/runtime/src/vm/virgl.ts`): virglrenderer
//! (`third_party/virglrenderer`) started on a WebGL2 context of the worker's canvas, inside the VM's own memory, run
//! from the ring the virtio GPU fills (`tm_gpu_link`). The worker drives it (only a worker can wait for the device and
//! hand pictures to the page): it calls the entry's turn whenever the device rings or a fence or a picture is due,
//! draws when told, and waits as long as the entry says.
//!
//! Built for wasm only (a static library, linked with virglrenderer by `cargo xtask wasm` as `module.toml` says);
//! elsewhere it is empty. Where each part is, and why: `design/gpu-ja.md`, section 10.
#![cfg_attr(target_family = "wasm", no_std)]
// (the 64-bit wasm's `core::arch::wasm64::memory_size` is a nightly API)
#![cfg_attr(target_arch = "wasm64", feature(simd_wasm64))]

#[cfg(target_family = "wasm")]
mod caps;
#[cfg(target_family = "wasm")]
mod commands;
#[cfg(target_family = "wasm")]
mod entry;
#[cfg(target_family = "wasm")]
mod fences;
#[cfg(target_family = "wasm")]
mod libc;
#[cfg(target_family = "wasm")]
mod present;
#[cfg(target_family = "wasm")]
mod room;
#[cfg(target_family = "wasm")]
mod shared;
#[cfg(target_family = "wasm")]
mod start;
#[cfg(target_family = "wasm")]
mod stats;
#[cfg(target_family = "wasm")]
mod webgl;
