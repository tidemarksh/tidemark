# RISC-V

`crates/engine/cpu/riscv64`: RV64, S-mode and U-mode. It is laid out like [AArch64](aarch64.md). There is no
M-mode: the machine answers SBI itself, as KVM does for QEMU's `virt`.

## State and semantics

- `arch.rs`: x0..x31, f0..f31, v0..v31 (VLEN 128), the CSRs of S-mode and U-mode.
- `rvc.rs`: compressed instructions, expanded to their 32-bit forms.
- `sem.rs`: integer instructions against `ops.rs`, with `exec.rs` (reference) and `probe.rs`: RV64IMAC, B,
  Zicond, Zacas, Zabha, Zicbo*, Zawrs, Zimop.
- `fp.rs`, `fpu.rs`: F, D, Zfh, Zfa. `vec.rs`: V, Zvbb, Zvfhmin.
- `step.rs`, `exc.rs`: one instruction, and traps.

## System

- `sys.rs`: CSRs, ECALL to SBI, SRET, WFI, SFENCE.VMA, interrupts.
- `mmu.rs`: Sv39, Sv48, Sv57 with Svade (A and D set by software). `tlb.rs` caches translations for the reference.
- `platform.rs`: device memory, the machine's CSRs (`time`, `stimecmp`), SBI, the interrupt lines.

The CPU models are RVA20 and RVA23 (`crates/system/platform/riscv64-virt/src/model.rs`), without H, Sscofpmf and
Supm. `tests/qemu.rs` compares U-mode code, vector code included, with QEMU's user mode.

## Translation

- `engine/rv.rs`: what the dispatcher needs from RISC-V, with the short path for ECALL and SRET.
- `engine/blocks.rs`, `engine/fast.rs`: the stage's blocks and the forms of common instructions.
- `engine/lower.rs`: one instruction as wasm. x1..x31 are wasm locals; there are no flags.
- `engine/rt.rs`, `engine/glue.rs`: runtime functions, and the glue on a miss of the inline TLB.
- `engine/switch.rs`: the targets of a switch's jump table.

Floating-point arithmetic, the high half of a product and the common AMOs are computed in wasm, and so are the
common vector instructions (`engine/vec.rs`) for the configuration of the `vsetvli` before them; the other vector
instructions, LR and SC, and the CSRs call the reference from translated code. RVA23 is the default model.

## Light machines

`third_party/linux/abi/riscv64` (see [user.md](user.md)): Sv48 page tables, the generic system call table with
`riscv_hwprobe`, riscv's signal frames returning through a `[sigpage]`. The vector unit is off for programs.
