# The AArch64 CPU

`crates/engine/cpu/aarch64` (`tm-cpu-aarch64`): Armv8.0-A in the 64-bit execution state, at EL0 and EL1, and its
translation. The parts are those of [the x86-64 CPU](x86_64.md); this page says where AArch64 differs.

## State and semantics

- `arch.rs`: the state of one processor (general registers, PC, PSTATE, SIMD and floating-point registers, the
  system registers of EL1 and EL0).
- `sem.rs`: the integer instructions (data processing, branches, loads and stores of general registers), written
  once against an operation interface (`ops.rs`), decoded from the A64 encoding. `exec.rs` performs them (the
  reference), `probe.rs` records what an instruction does (where control goes, which registers, memory).
- `fp.rs`, `fpu.rs`, `simd.rs`: floating point and Advanced SIMD (Armv8.0, without half-precision arithmetic, the
  dot products or the cryptographic extension), run directly on the state by the reference, with Arm's
  floating-point pseudocode (`fpu.rs`: rounding, NaN handling, estimates).
- `step.rs`: one instruction, with the delivery of exceptions and interrupts (`exc.rs`).

## The system part

- `sys.rs`: exception generation (SVC, HVC, SMC, BRK), ERET, the system registers (MRS, MSR), PSTATE, hints (WFI,
  WFE), and the maintenance instructions (DC, IC, TLBI, AT).
- `mmu.rs`: stage 1 translation of the EL1&0 regime with the 4 KiB granule (VMSAv8-64): the walk, the permission
  checks, AT's result. `tlb.rs` is the reference's memory of translations, forgotten when the system says they
  changed.
- `platform.rs`: what a processor asks of the machine (device memory, the generic timer, the GIC's interrupt lines).

The crate's tests compare EL0 code with QEMU's user mode (`tests/qemu.rs`, with `qemu-aarch64` and clang); `src/tests.rs`
has what that cannot reach.

## Translation

`engine/` is AArch64's side of the translating engine:

- `arm.rs`: what the dispatcher needs: the context block to and from the state, the interrupts before a turn, the
  reference run a burst of instructions at a time, the effects of system instructions.
- `blocks.rs`: the block interpreter.
- `lower.rs`: one instruction as wasm; the engine's shared code (`tm_engine::flow`, `unit`) finds a function's code
  and assembles the unit.
- `rt.rs`: the runtime functions translated code calls.

AArch64's translation is the engine's earlier form: x86's has since gained registers kept in wasm locals across a
unit, flags computed inside it, vector and floating-point operations in wasm SIMD, and the system calls' short path.
AArch64 is slower than x86 by about three times for the same work, and is to be brought to x86's form, the parts
both do alike moved into the engine's shared code (see [adding-an-instruction-set.md](adding-an-instruction-set.md)).

## A processor under an operating system outside it

`user.rs`: for light machines, a processor that runs EL0 only, with the system registers the kernel gives once, on a
program's registers where the kernel keeps them; an exception to EL1 ends the run.
