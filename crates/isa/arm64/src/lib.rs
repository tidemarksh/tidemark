//! arm64 as the guest sees it: Armv8.0-A, the 64-bit execution state (AArch64 in the Arm Architecture Reference
//! Manual), at EL0 and EL1.
//!
//! Nothing in this crate depends on how an execution engine represents guest code or guest state. The same shape
//! as `tm-isa-x86_64`:
//!
//! - [`arch::ArchState`]: the state a guest can observe.
//! - [`ops::Ops`] and [`sem`]: the meaning of the integer instructions, written once against an operation interface
//!   that a backend performs at once ([`exec::Exec`]) or records (a translating engine).
//! - [`sys`], [`fp`], [`mmu`], [`exc`]: system instructions, floating point and SIMD, translation, exceptions, as
//!   functions of an `ArchState`, the guest memory ([`mem::Memory`]) and the machine ([`platform::Platform`]).
//! - [`step::step`]: one instruction. Repeating it is the reference execution.
//! - [`engine`]: the engines that run guest code (the interpreting one, and the translating one).

pub mod arch;
pub mod engine;
pub mod exc;
pub mod exec;
pub mod fp;
pub mod fpu;
pub mod mem;
pub mod mmu;
pub mod ops;
pub mod platform;
pub mod probe;
pub mod sem;
pub mod simd;
pub mod step;
pub mod sys;
pub mod tlb;

#[cfg(test)]
mod tests;

pub use arch::ArchState;
pub use mem::Memory;
pub use platform::Platform;

/// arm64 at the engine boundary: its state, and the machine as a running vCPU sees it.
pub struct Arm64;

impl tm_engine_api::Isa for Arm64 {
    type State = ArchState;
    type Machine<'m> = dyn Platform + 'm;
}
