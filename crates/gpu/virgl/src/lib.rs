//! The guest OpenGL renderer, for the machine tab's GPU worker (`packages/runtime/src/vm/virgl.ts`): virglrenderer
//! (`third_party/virglrenderer`) started on a WebGL2 context of the worker's canvas, inside the VM's own memory, run
//! from the ring the virtio GPU fills (`tm_gpu_link`). The worker drives it (only a worker can wait for the device and
//! hand pictures to the page): it calls the entry's turn whenever the device rings or a fence or a picture is due,
//! draws when told, and waits as long as the entry says.
//!
//! Built for wasm only (a static library, linked with virglrenderer by `cargo xtask wasm` as `module.toml` says);
//! elsewhere it is empty. Where each part is, and why: `design/gpu-ja.md`, section 10.
#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(target_arch = "wasm32")]
mod caps;
#[cfg(target_arch = "wasm32")]
mod commands;
#[cfg(target_arch = "wasm32")]
mod entry;
#[cfg(target_arch = "wasm32")]
mod fences;
#[cfg(target_arch = "wasm32")]
mod libc;
#[cfg(target_arch = "wasm32")]
mod present;
#[cfg(target_arch = "wasm32")]
mod room;
#[cfg(target_arch = "wasm32")]
mod shared;
#[cfg(target_arch = "wasm32")]
mod start;
#[cfg(target_arch = "wasm32")]
mod stats;
#[cfg(target_arch = "wasm32")]
mod webgl;
