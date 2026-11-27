//! (the driver: wasm only)
// (the bindings name Vulkan's and WebGPU's constants as C does)
#![allow(non_upper_case_globals)]

mod buffer;
mod chain;
mod command;
mod copy;
mod descriptor;
mod device;
mod draw;
mod entry;
mod format;
mod guest;
mod image;
mod instance;
mod memory;
mod physical;
mod pipeline;
mod render;
mod sampler;
mod shader;
mod submit;
mod sync;
mod webgpu;
