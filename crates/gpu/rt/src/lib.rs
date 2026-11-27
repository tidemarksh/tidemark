//! What a no_std library linked into an Emscripten module (a renderer in the machine tab's GPU worker) needs: its
//! allocator (Emscripten's malloc), its panic, the log, the clock, its state on the worker's one thread, its room in the
//! VM's memory, the pool of the memory it shares with the guest, and its reach into the guest's memory, where that
//! pool and the guest's pages are (`guest`).
//!
//! Built for wasm only; elsewhere only the pool's bookkeeping (`runs`), for its tests.
#![cfg_attr(target_family = "wasm", no_std)]

pub mod runs;
#[cfg(target_family = "wasm")]
mod wasm;
#[cfg(target_family = "wasm")]
pub use wasm::*;
