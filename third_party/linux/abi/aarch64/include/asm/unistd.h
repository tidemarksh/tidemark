/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * AArch64's system calls. For the kernel, what arch/arm64/include/asm/unistd.h
 * gives without 32-bit programs: the numbers (asm/unistd_64.h, made from the
 * generic table with arm64's ABIs: arch/wasm/kernel/Makefile.syscalls) and the
 * calls arm64 has.
 */
#ifndef _ASM_WASM_AARCH64_UNISTD_H
#define _ASM_WASM_AARCH64_UNISTD_H

#include_next <asm/unistd.h>

#ifdef __KERNEL__

#include <asm/unistd_64.h>

#define NR_syscalls (__NR_syscalls)

#define __ARCH_WANT_SYS_CLONE
#define __ARCH_WANT_NEW_STAT

#endif

#endif
