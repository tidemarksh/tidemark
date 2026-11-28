//! x86-64's translating engine. The dispatcher is `tm_engine::dispatch`'s; what it needs of x86 is here: the
//! instruction set's side of the dispatcher ([`X86`]), the runtime functions translated code calls (`rt`), the
//! emitter, how a function's code is found (`unit`), the interpreter of decoded blocks for code not translated yet (`blocks`), and the reference
//! interpreter used to check the translations (`interpreting`).

pub mod blocks;
pub mod emit;
pub mod interpreting;
pub mod rt;
pub mod simd;
pub mod unit;
mod x86;

pub use tm_engine::dispatch::{HOT, TranslatingEngine, TranslatingVcpu};
pub use tm_engine::host;
pub use x86::{X86, is_terminal};
