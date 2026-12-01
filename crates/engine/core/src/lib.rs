//! The part of the engine that does not depend on the instruction set: where translated code lives and runs
//! ([`host`]), how a function's code is found ([`unit`]). Each instruction set plugs in what is its own (its
//! decoding and its lowering to wasm) from `isa/<name>`.

pub mod dispatch;
pub mod emit;
pub mod flow;
pub mod fpa;
pub mod hash;
pub mod host;
pub mod interp;
pub mod interp_tlb;
pub mod isa;
pub mod layout;
pub mod rt;
pub mod shape;
pub mod simd;
pub mod stack;
pub mod stage;
pub mod translator;
pub mod unit;
pub mod wasm;
