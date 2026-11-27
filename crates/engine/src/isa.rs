//! What an instruction set plugs into the engines, in one place:
//!
//! - [`Insns`]: what each instruction does to control flow, for the search for a function's code ([`crate::unit`]);
//! - [`Lowering`]: one instruction as wasm and where the guest's registers live, for the assembly of a unit's
//!   function ([`crate::flow`]), on the shared emitter base ([`crate::emit::Base`]);
//! - [`Arch`]: the state, the runtime, address translation, the context block, interrupts, the block interpreter and the
//!   reference, a unit's translation, for the translating engine's dispatcher ([`crate::dispatch`]);
//! - [`Interpret`]: one instruction by the reference, for the interpreting engine ([`crate::interp`]), which may
//!   remember translations in a [`crate::interp_tlb::Table`].

pub use crate::dispatch::Arch;
pub use crate::flow::Lowering;
pub use crate::interp::Interpret;
pub use crate::unit::Insns;
