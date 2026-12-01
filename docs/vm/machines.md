# Machines

## Kinds

| Kind           | Runs                                                                           |
| -------------- | ------------------------------------------------------------------------------ |
| x86-64 (Q35)   | x86-64 operating systems on a PC with UEFI                                     |
| AArch64 (virt) | AArch64 operating systems on QEMU's Arm board with UEFI                        |
| RISC-V (virt)  | RISC-V operating systems on QEMU's RISC-V board with UEFI                      |
| Linux, light   | Linux programs (x86-64, 32-bit x86, AArch64, RISC-V) on the app's Linux kernel |

A light machine has no firmware and boots faster, but runs only Linux with the app's kernel.

## Creating one

**Install from an ISO**, **From a cloud image**, **From an existing disk**, **Empty machine**, or **Linux, light**.

## Sizes

| Size   | Processors | Memory | Disk   |
| ------ | ---------- | ------ | ------ |
| Small  | 1          | 2 GiB  | 16 GiB |
| Medium | 2          | 4 GiB  | 32 GiB |
| Large  | 4          | 8 GiB  | 64 GiB |

Under **Advanced** you can set up to 64 processors and 64 GiB of memory.

## CPU model

x86-64 machines: x86-64-v2 (default) or x86-64-v1. AArch64 machines: Armv8.0-A. RISC-V machines: RVA20 (default)
or RVA23 (Ubuntu 26.04 needs RVA23).

## Boot

Machines boot through UEFI in the boot order you set. x86-64 machines can also boot a Linux kernel directly: import
a kernel and initrd as boot files on the Storage page, then set them under **Advanced**.
