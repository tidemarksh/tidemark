# Adding an instruction set

What a new instruction set (RISC-V, `riscv64`) needs, in the order it can be built. Its name is the one Rust, QEMU
and the guest's `uname -m` use; its machine kind is `riscv64-virt` (QEMU's `virt` board).

## 1. The CPU, run by the reference

`crates/engine/cpu/riscv64` (`tm-cpu-riscv64`), laid out as [AArch64's](aarch64.md), without its `engine` module:

- the state (`arch.rs`): RV64GC's registers, the privilege levels (M, S, U) and the CSRs, serialisable (a saved
  machine keeps it);
- decoding and the instructions' meaning, written once against an operation interface (`ops.rs`, `sem.rs`), with a
  backend that performs them at once (`exec.rs`, the reference) and one that records what an instruction touches
  (`probe.rs`);
- the system part: exceptions and interrupts, the privileged instructions, the CSRs, Sv39 and Sv48 translation
  (`mmu.rs`), SBI calls where the machine answers them;
- `impl tm_engine_api::Isa`: what the engine's boundary needs of an instruction set ([engine.md](engine.md)), and
  the processor's platform trait (what it asks of the machine);
- tests of the instructions against QEMU's user mode, as AArch64's (`tests/qemu.rs`).

With this, the reference engine (`InterpEngine`) runs the instruction set: nothing of the translating engine is
needed yet.

## 2. The machine kind

`crates/system/platform/riscv64-virt` ([machines.md](machines.md)): QEMU's `virt` address map, the interrupt
controllers (PLIC or APLIC, ACLINT for the timers and the processors' interrupts), a 16550 UART, the generic PCI
Express host, a device tree. The PCI bus, its ECAM window, the INTx lines and the device tree's writer are
`crates/io/devices`' and are shared; its `state.rs` saves every device for Suspend. A feature for it in
`crates/system/wasm` and `tools/run`.

## 3. The firmware

OpenSBI (BSD-2-Clause) with EDK2's RISC-V virt platform or U-Boot, built by `cargo xtask firmware` from
`third_party/<project>/<kind>.toml`.

## 4. Booting on the terminal

`tm-run --machine riscv64-virt --engine interp` boots Debian's riscv64 cloud image to a shell: the first goal. The
native tests (`TM_NATIVE_MACHINES`, `TM_NATIVE_ENGINES=interp`) and, once the kind's module is built, the browser
tests (`TM_BROWSER_MACHINES`) take the new kind.

## 5. The translation

The instruction set's side of the translating engine: its block interpreter, a unit's code found from its entry,
one instruction as wasm, the runtime functions translated code calls, the context block to and from its state. The
engine's shared translating code is being reworked: x86's translation ([x86_64.md](x86_64.md)) is the form the
others follow, and what x86 and AArch64 do alike is being moved into the engine's shared code. A new instruction
set's translation starts once that is done, and then writes only what is its own: its instructions as wasm, its
registers' places, its flags if it had any (RISC-V has none).

## Checks

The same as every change ([CONTRIBUTING.md](../../CONTRIBUTING.md)), plus the instruction set's tests against QEMU
and, from step 5, its golden translations (`tests/fixtures/riscv64`: `tests/fixtures/fns.c` compiled for it) and the
native comparison of the reference with translated code.
