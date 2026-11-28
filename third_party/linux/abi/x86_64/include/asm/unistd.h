/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * x86-64's system calls. For the kernel, what arch/x86/include/asm/unistd.h
 * gives a 64-bit kernel: the numbers (asm/unistd_64.h, made from x86's table:
 * arch/wasm/kernel/Makefile.syscalls), the old calls x86-64 has, and with
 * 32-bit programs (IA32_EMULATION) their numbers (asm/unistd_32_ia32.h) and
 * the compat calls x86-64 has for them.
 */
#ifndef _ASM_WASM_X86_64_UNISTD_H
#define _ASM_WASM_X86_64_UNISTD_H

#include_next <asm/unistd.h>

#ifdef __KERNEL__

#include <asm/unistd_64.h>

#define NR_syscalls (__NR_syscalls)

#ifdef CONFIG_IA32_EMULATION
#include <asm/unistd_32_ia32.h>
#define IA32_NR_syscalls (__NR_ia32_syscalls)
#define __ARCH_WANT_COMPAT_STAT
#define __ARCH_WANT_COMPAT_SYS_PREADV64
#define __ARCH_WANT_COMPAT_SYS_PWRITEV64
#define __ARCH_WANT_COMPAT_SYS_PREADV64V2
#define __ARCH_WANT_COMPAT_SYS_PWRITEV64V2
#endif

#define __ARCH_WANT_SYS_TIME
#define __ARCH_WANT_SYS_UTIME
#define __ARCH_WANT_NEW_STAT
#define __ARCH_WANT_OLD_READDIR
#define __ARCH_WANT_OLD_STAT
#define __ARCH_WANT_SYS_ALARM
#define __ARCH_WANT_SYS_FADVISE64
#define __ARCH_WANT_SYS_GETHOSTNAME
#define __ARCH_WANT_SYS_GETPGRP
#define __ARCH_WANT_SYS_NICE
#define __ARCH_WANT_SYS_OLDUMOUNT
#define __ARCH_WANT_SYS_OLD_GETRLIMIT
#define __ARCH_WANT_SYS_OLD_UNAME
#define __ARCH_WANT_SYS_PAUSE
#define __ARCH_WANT_SYS_SIGNAL
#define __ARCH_WANT_SYS_SIGPENDING
#define __ARCH_WANT_SYS_SIGPROCMASK
#define __ARCH_WANT_SYS_SOCKETCALL
#define __ARCH_WANT_SYS_TIME32
#define __ARCH_WANT_SYS_UTIME32
#define __ARCH_WANT_SYS_WAITPID
#define __ARCH_WANT_SYS_FORK
#define __ARCH_WANT_SYS_VFORK
#define __ARCH_WANT_SYS_CLONE

#endif /* __KERNEL__ */

#endif
