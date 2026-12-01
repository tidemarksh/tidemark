# Adding an instruction set

The steps, as RISC-V (`riscv64`, machine kind `riscv64-virt`) took them ([riscv64.md](riscv64.md)).

## 1. The CPU

Create `crates/engine/cpu/<isa>`, laid out like [AArch64](aarch64.md):

- state (serialisable, within `tm_engine_api::shared::STATE_MOST` bytes)
- decoding and semantics against an `ops.rs` interface, with `exec.rs` and `probe.rs`
- exceptions, interrupts, privileged instructions, the MMU
- `impl tm_engine_api::Isa` and the processor's platform trait
- tests against QEMU's user mode

The reference engine can run it at this point (`engine::Interpreting`).

## 2. The machine

Create `crates/system/platform/<kind>` ([machines.md](machines.md)) with QEMU's layout. Use the shared PCI host,
ECAM and device tree code in `crates/io/devices` (`ecam.rs`) and the boot order in `tm_machine`. Add a feature to
`crates/system/wasm` and `tools/run`.

## 3. Firmware

EDK2, built by `cargo xtask firmware` (`third_party/edk2/<kind>.toml`). RISC-V needs no OpenSBI: the machine
answers SBI.

## 4. Translation

Implement the engine's traits (`Arch`, `Stage`, `Insns`, `Lowering`) in `engine/`, with the runtime functions, the
glue and the fast forms; add a feature to `crates/engine/wasm`. Add golden tests (`tests/fixtures/<isa>`) and the
machine to `tests/native.rs` (the interpreter and translation must give the same output).

## 5. Light machines

Add `third_party/linux/abi/<isa>`, the kind's defconfig, and the instruction set to `build.toml`; a first program in
`tests/user`.
