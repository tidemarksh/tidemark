//! The guest OpenGL renderer's entry, for the machine tab's GPU worker (`packages/runtime/src/vm/gpu-worker.ts`):
//! virglrenderer (`third_party/virglrenderer`, its port to Emscripten and WebGL2 included) started on a WebGL2 context
//! of the worker's canvas, inside the VM's own memory, run from the ring the virtio GPU fills (`tm_gpu_link`).
//!
//! The worker drives it, as only the worker can wait for the device and hand pictures to the page: it calls
//! [`tm_gpu_virgl_turn`] whenever the device rings or a fence or a picture is due, draws when told, and waits as long
//! as [`tm_gpu_virgl_wait_ms`] says. Everything else is here: the records run in order, the fences made and passed,
//! the capability sets, the scanout, the cursor's image, the timings.
//!
//! Built for wasm only (a static library, linked by `cargo xtask wasm` as `module.toml` says); elsewhere it is empty.
#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(target_arch = "wasm32")]
mod present;
#[cfg(target_arch = "wasm32")]
mod renderer;
#[cfg(target_arch = "wasm32")]
mod rt;
