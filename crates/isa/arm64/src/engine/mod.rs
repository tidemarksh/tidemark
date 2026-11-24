//! The arm64 engines: the interpreting one ([`interp`]), and the translating one, of the same kind as x86's
//! (design/arm64-ja.md, A5).

pub mod interp;
pub mod tlb;

pub use interp::InterpEngine;
