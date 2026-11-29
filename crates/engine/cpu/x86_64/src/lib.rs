//! x86-64 as the guest sees it.
//!
//! The state and the instructions' meaning do not depend on how an execution engine represents guest code; the
//! translating engine's side of x86 is here too ([`engine`]).
//!
//! - [`arch::ArchState`]: the state a guest can observe.
//! - [`ops::Ops`] and `sem*`: the meaning of the instructions, written once against an operation interface that a
//!   backend performs at once ([`exec::Exec`]) or records (a translating engine).
//! - `sys`, [`paging`], [`step`]: the system side, as functions of an `ArchState`, the guest memory
//!   ([`linmem::LinearMem`]) and the machine ([`platform::Platform`]). They return the [`effect::SysEffect`]s an
//!   engine must honour.
//! - [`step::step`]: one instruction. Repeating it is the reference execution. Code that is not 64-bit (real mode,
//!   16- and 32-bit protected mode, compatibility mode) is executed by [`legacy`].

pub mod arch;
pub mod effect;
/// The translating engine (one guest function becomes one wasm function).
pub mod engine;
pub mod exec;
pub mod flags;
pub mod legacy;
pub mod linmem;
pub mod model;
pub mod ops;
pub mod paging;
pub mod platform;
pub mod probe;
pub mod sem;
pub mod sem_mmx;
pub mod sem_sse;
pub mod step;
pub mod sys;
pub mod user;
pub mod x87;

#[cfg(all(test, target_arch = "x86_64", target_os = "linux"))]
mod native_tests;

pub use arch::ArchState;
pub use effect::{Access, Exception, SysEffect};
pub use linmem::{LinearMem, WalkMem};
pub use platform::Platform;

/// x86-64 at the engine boundary: its state, and the machine as a running vCPU sees it.
pub struct X86_64;

impl tm_engine_api::Isa for X86_64 {
    type State = ArchState;
    type Machine<'m> = dyn Platform + 'm;
}
pub use step::{Step, step};
