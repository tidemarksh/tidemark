# Adding an instruction set

The steps for RISC-V (`riscv64`, machine kind `riscv64-virt`).

## 1. The CPU

Create `crates/engine/cpu/riscv64`, laid out like [AArch64](aarch64.md) but without `engine/`:

- state: RV64GC registers, privilege levels, CSRs (serialisable)
- decoding and semantics against an `ops.rs` interface, with `exec.rs` and `probe.rs`
- exceptions, interrupts, privileged instructions, Sv39 and Sv48
- `impl tm_engine_api::Isa` and the processor's platform trait
- tests against QEMU's user mode

The reference engine can run it at this point.

## 2. The machine

Create `crates/system/platform/riscv64-virt` ([machines.md](machines.md)) with QEMU's `virt` layout: PLIC or
APLIC, ACLINT, 16550, PCI Express, a device tree. Use the shared PCI, ECAM and device tree code in
`crates/io/devices`. Add a feature to `crates/system/wasm` and `tools/run`.

## 3. Firmware

OpenSBI with EDK2 or U-Boot, built by `cargo xtask firmware`.

## 4. Boot

Goal: `tm-run --machine riscv64-virt --engine interp` boots Debian's riscv64 cloud image to a shell.

## 5. Translation

The translation code is being reworked so that what x86 and AArch64 share moves into the engine. Start this step
after that. A new instruction set then only provides its instructions as wasm, its register layout, and its
runtime functions.

Add golden tests (`tests/fixtures/riscv64`) at this step.
