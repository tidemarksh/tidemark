//! (the renderer: wasm only)

mod caps;
mod commands;
mod entry;
mod fences;
mod fibers;
mod libc;
mod room;
mod start;

// (the driver vkr links to by name: its symbols must be in the module)
pub use tm_gpu_vulkan as _;
