# Light machines

The code calls them `user`. They run a distribution's Linux programs (x86-64, 32-bit x86, AArch64, RISC-V) on a Linux
kernel compiled to wasm. The processors run user mode only; no PC is emulated.

## The kernel

`third_party/linux`:

- `arch/wasm`: our architecture port.
- `abi/<isa>`: system call tables, signal frames and registers for each program instruction set.
- `patches/`: changes to Linux's common code, one per patch.

The configuration starts from Debian's cloud kernel, with `arch/wasm/configs/<isa>_defconfig` on top. Modules are
built in. `cargo xtask linux` builds each instruction set twice, for 32-bit and 64-bit guest memory. This directory
is GPL-2.0.

The kernel runs on each processor's thread and switches tasks with JSPI.

## Interface with the engine

- When it creates a processor, the kernel gives the engine the control register values and where each task's
  registers are stored.
- `tm_vcpu_run_regs` runs the current task's user code on those registers until a system call or exception.
- When the kernel changes page tables or writes code, it tells the engine which translations to drop.

## Devices

`crates/user/wasm`: disks, network cards, CD/DVD drives, a virtio GPU with keyboard and tablet, and the cloud-init
seed, on a PCI bus described by a device tree. These are the same devices the machines use.

## Page

`packages/user` runs the kernel with one thread per processor, plus the engine's threads, a disk thread, the
network thread and a timer watcher. It supports power, Ctrl+Alt+Del, Pause and Suspend.
