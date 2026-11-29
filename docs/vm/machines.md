# Machines

## Kinds

| Kind           | What it is                                                                                                                                                                                        |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| x86-64 (Q35)   | a PC with QEMU's q35 chipset and UEFI firmware: runs x86-64 operating systems unmodified                                                                                                          |
| AArch64 (virt) | QEMU's Arm `virt` board with UEFI firmware: runs AArch64 operating systems unmodified                                                                                                             |
| Linux, light   | Linux programs (x86-64, 32-bit x86, or AArch64) on a Linux kernel built for WebAssembly: no firmware, no PC; the distribution's programs from a cloud image or a disk, with the kernel of the app |

A light machine starts faster and its system calls are cheap, but it runs only Linux, with the app's kernel (no
kernel modules of your own).

## Ways to create one

**Install from an ISO**, **From a cloud image**, **From an existing disk** (a disk image you imported),
**Empty machine** (disks only, to install on later), or **Linux, light**.

## Size

| Size   | Processors | Memory | Disk   |
| ------ | ---------- | ------ | ------ |
| Small  | 1          | 2 GiB  | 16 GiB |
| Medium | 2          | 4 GiB  | 32 GiB |
| Large  | 4          | 8 GiB  | 64 GiB |

Each can be changed under **Advanced**: up to 64 processors and 64 GiB of memory. A guest's memory is taken from
your computer's: give it what the guest needs.

## CPU model

An x86-64 machine's processor is x86-64-v2 (SSE3 to SSE4.2) or x86-64-v1; an AArch64 one is Armv8.0-A.

## Booting

A machine boots through UEFI, from its disks and CD/DVD drives in the boot order you choose. An x86-64 machine can
also start a Linux kernel directly: a kernel and an initial RAM disk imported as boot files on the Storage page, with
its command line (under **Advanced**).
