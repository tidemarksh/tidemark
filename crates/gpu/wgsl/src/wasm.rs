//! (the translation: wasm only)
// (the bindings name Mesa's constants as C does)
#![allow(non_upper_case_globals)]

mod alu;
mod emit;
mod interface;
mod intrinsic;
mod nir;
mod prepare;
mod tex;

pub use emit::{Base, Dim, Resource, Sample, Stage, Translated, options, translate};
