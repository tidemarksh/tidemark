//! Floating point and Advanced SIMD: run directly on the state (as x86's x87 is), by the reference meaning.

use crate::arch::ArchState;
use crate::mem::Memory;
use crate::sys::{self, Sys};

/// The floating-point or SIMD instruction `i`.
pub fn exec<M: Memory + ?Sized>(st: &mut ArchState, _mem: &mut M, i: u32) -> Sys {
    if !sys::fp_enabled(st) {
        return Sys::Raise {
            exc: sys::fp_trap(),
            next: false,
        };
    }
    Sys::Unsupported(format!(
        "floating point and SIMD are not here yet ({i:#010x})"
    ))
}
