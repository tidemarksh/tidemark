//! The guest Vulkan renderer's shader compiler: Mesa's NIR (Mesa makes it from the guest's SPIR-V) to WGSL, for the
//! browser's WebGPU. NIR is changed only by Mesa's own passes (`prepare`); the rest reads it and writes WGSL text.
//!
//! How values are written: every 32-bit value is a `u32` (or a vector of them), bit-cast to `f32` or `i32` by each
//! operation that wants one (NIR has no types; the browser's WGSL compiler removes the casts); booleans are `bool`.
//! Uniform and storage buffers are arrays of words read at NIR's byte offsets. Vulkan's descriptor bindings become
//! WebGPU's as `layout` numbers them; the driver numbers its bind groups the same way.
//!
//! The translation is built for wasm only (it links Mesa, in the renderer's module); `layout` is everywhere.
#![cfg_attr(target_family = "wasm", no_std)]

extern crate alloc;

pub mod layout;

#[cfg(target_family = "wasm")]
mod wasm;
#[cfg(target_family = "wasm")]
pub use wasm::*;
