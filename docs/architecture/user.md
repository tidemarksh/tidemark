# Light machines (user)

The app calls them _light machines_; the code calls them `user`, as QEMU calls its emulation of programs alone. A
light machine runs a distribution's own Linux programs (x86-64, 32-bit x86, AArch64), unmodified, on a Linux kernel
built for WebAssembly: the processors run user mode only, and the kernel, compiled to wasm, runs natively in the
browser. Nothing of a PC is emulated under it.

## The kernel

`third_party/linux`: Linux 7.3 at a fixed commit, our architecture (`arch/wasm`), the instruction sets of the user
programs (`abi/<instruction set>`: their system call tables, signal frames, registers), and our changes to Linux's
common parts (`patches/`, one change each: building a wasm object, tasks whose stacks stay on their processor,
saving every task's state for Suspend, ...). It is configured with the features of Debian's cloud kernel
(`arch/wasm/configs/debian-13-cloud-*.config`) with `arch/wasm/configs/<instruction set>_defconfig` over it, its
modules built in (it loads none). `cargo xtask linux` builds it with clang and the wasm-ld of `third_party/llvm`, for
each instruction set, twice: for a guest memory of at most 4 GiB (32-bit) and for a larger one (64-bit). Linux is
GPL-2.0, and so is what is in `third_party/linux`.

What runs on a processor's thread is the kernel: it switches tasks with JavaScript Promise Integration (JSPI), and
asks the engine to run a task's user code.

## Its contract with the engine

The engine's side is the operating system outside the processors ([engine.md](engine.md)):

- When it makes a processor, the kernel gives the engine the control registers' values and where each of its tasks'
  registers are (`pt_regs` and the FPU's state, in the guest's memory).
- `tm_vcpu_run_regs` runs the current task's user code on its registers in place, until a system call or an
  exception: the engine returns with why, and the kernel handles it as its entry would on hardware.
- When the kernel changes page tables or writes code, it tells the engine which translations to drop.

The engine does not know it is Linux: what is Linux's (the registers' layout, the system call numbers) is the
kernel's.

## Devices

`crates/user/wasm` is the light machines' devices, one wasm module: virtio disks, network cards, CD/DVD drives
(virtio SCSI), the screen (a virtio GPU with VirGL and Venus, the keyboard, the tablet) and the cloud-init seed, on
a PCI bus behind an ECAM window, in a device tree the module writes for the kernel. They are `crates/io/devices`'
devices, as the machines use them; their messages (MSI-X) go to the processors as the kernel expects.

## The page

`packages/user`: the kernel on the guest's memory, a thread for each processor (each with its own instance of the
kernel), the engine's threads, the disks' thread, the network's (`packages/net`, as the machines'), and a watcher of
the processors' timers. It does what the app does with a machine: power, Ctrl+Alt+Del, Pause, Suspend (every task's
state is in memory, so the kernel parks them and the page saves the memory).

`cargo xtask wasm user` builds the devices' module; the kernels and a description of each light machine kind go to
`packages/webui/public/user/`.
