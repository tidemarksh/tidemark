# AArch64

`crates/engine/cpu/aarch64`: Armv8.0-A, 64-bit, EL0 and EL1. It is laid out like [x86-64](x86_64.md).

## State and semantics

- `arch.rs`: registers, PSTATE, SIMD and FP registers, EL1 and EL0 system registers.
- `sem.rs`: integer instructions against `ops.rs`, with `exec.rs` (reference) and `probe.rs`.
- `fp.rs`, `fpu.rs`, `simd.rs`: floating point and Advanced SIMD, following Arm's pseudocode. No half precision,
  dot product or crypto extensions.
- `step.rs`, `exc.rs`: one instruction, and exception delivery.

## System

- `sys.rs`: SVC, HVC, ERET, system registers, WFI, cache and TLB maintenance.
- `mmu.rs`: stage 1 translation with 4 KiB pages. `tlb.rs` caches translations for the reference.
- `platform.rs`: device memory, the generic timer, GIC interrupt lines.

`tests/qemu.rs` compares EL0 code with QEMU's user mode.

## Translation

- `engine/arm.rs`: what the dispatcher needs from AArch64.
- `engine/blocks.rs`: the block interpreter.
- `engine/lower.rs`: one instruction as wasm. The engine's shared code (`tm_engine::flow`, `unit`) builds the unit.
- `engine/rt.rs`: runtime functions.

AArch64 translation is about three times slower than x86's. It lacks what x86 has since gained: registers in wasm
locals across a unit, flags computed inline, SIMD in wasm, and the system call short path. It will move to x86's
form, with the common parts moved into the engine.

## Light machines

`user.rs` is a processor that runs EL0 only. An exception to EL1 ends the run.
