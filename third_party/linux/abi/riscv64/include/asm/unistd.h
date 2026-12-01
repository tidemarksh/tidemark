/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * RISC-V's system calls. For the kernel, what arch/riscv/include/asm/unistd.h
 * gives for RV64: the numbers (asm/unistd_64.h, made from the generic table
 * with riscv's ABIs: arch/wasm/kernel/Makefile.syscalls) and the calls riscv
 * has.
 */
#ifndef _ASM_WASM_RISCV64_UNISTD_H
#define _ASM_WASM_RISCV64_UNISTD_H

#include_next <asm/unistd.h>

#ifdef __KERNEL__

#include <asm/unistd_64.h>

#define NR_syscalls (__NR_syscalls)

#define __ARCH_WANT_SYS_CLONE
#define __ARCH_WANT_NEW_STAT
#define __ARCH_WANT_SET_GET_RLIMIT
#define __ARCH_WANT_MEMFD_SECRET

#endif

#endif
