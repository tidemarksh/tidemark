//! What a no_std library linked into an Emscripten module (a renderer in the machine tab's GPU worker) needs: its
//! allocator (Emscripten's malloc), its panic, the log, the clock, its state on the worker's one thread, its room in the
//! VM's memory, and the pool of the memory it shares with the guest.
//!
//! Built for wasm only; elsewhere only the pool's bookkeeping (`runs`), for its tests.
#![cfg_attr(target_family = "wasm", no_std)]
// (the 64-bit wasm's `core::arch::wasm64::memory_size` is a nightly API)
#![cfg_attr(target_arch = "wasm64", feature(simd_wasm64))]

pub mod runs;
#[cfg(target_family = "wasm")]
mod wasm;
#[cfg(target_family = "wasm")]
pub use wasm::*;
