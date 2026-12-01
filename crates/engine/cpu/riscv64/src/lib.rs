//! RISC-V as the guest sees it: RV64 at S-mode and U-mode, with the extensions of the RVA23 profile but the
//! hypervisor's.
//!
//! Nothing in this crate depends on how an execution engine represents guest code or guest state. The same shape
//! as `tm-cpu-aarch64`:
//!
//! - [`arch::ArchState`]: the state a guest can observe.
//! - [`ops::Ops`] and [`sem`]: the meaning of the integer instructions, written once against an operation interface
//!   that a backend performs at once ([`exec::Exec`]) or records ([`probe`], a translating engine).
//! - [`rvc`]: the compressed instructions as the 32-bit ones they stand for.
//! - [`sys`], [`fp`], [`mmu`], [`exc`]: system instructions and CSRs, floating point, translation, traps, as
//!   functions of an `ArchState`, the guest memory ([`mem::Memory`]) and the machine ([`platform::Platform`]).
//! - [`step::step`]: one instruction. Repeating it is the reference execution.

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
pub mod rvc;
pub mod sem;
pub mod step;
pub mod sys;
pub mod tlb;
pub mod user;
pub mod vec;

#[cfg(test)]
mod tests;

pub use arch::ArchState;
pub use mem::Memory;
pub use platform::Platform;

/// RISC-V at the engine boundary: its state, and the machine as a running vCPU sees it.
pub struct Riscv64;

impl tm_engine_api::Isa for Riscv64 {
    type State = ArchState;
    type Machine<'m> = dyn Platform + 'm;
}
