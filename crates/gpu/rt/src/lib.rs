//! What a no_std library linked into an Emscripten module (a renderer in the machine tab's GPU worker) needs: its
//! allocator (Emscripten's malloc), its panic, the log, the clock, and its state on the worker's one thread.
//!
//! Built for wasm only; elsewhere it is empty.
#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(target_arch = "wasm32")]
mod wasm;
#[cfg(target_arch = "wasm32")]
pub use wasm::*;
