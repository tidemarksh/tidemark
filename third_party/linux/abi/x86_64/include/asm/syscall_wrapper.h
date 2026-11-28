/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * x86-64's system calls take the user registers: each SYSCALL_DEFINE makes
 * __x64_sys_<name>(const struct pt_regs *), which takes its arguments from
 * rdi, rsi, rdx, r10, r8 and r9, as arch/x86/include/asm/syscall_wrapper.h
 * does for a 64-bit kernel. Every entry of the table has that one type, which
 * wasm needs: a call through a table of functions traps if the type differs.
 * (No aliases: a function calls the next instead.) Not yet ia32's (32-bit
 * programs come later).
 */
#ifndef _ASM_WASM_X86_64_SYSCALL_WRAPPER_H
#define _ASM_WASM_X86_64_SYSCALL_WRAPPER_H

#include <asm/ptrace.h>

extern long __x64_sys_ni_syscall(const struct pt_regs *regs);
/* (linux/syscalls.h declares the sys_* functions only without a wrapper) */
asmlinkage long sys_ni_syscall(void);

#define SC_X86_64_REGS_TO_ARGS(x, ...)					\
	__MAP(x,__SC_ARGS						\
		,,regs->di,,regs->si,,regs->dx				\
		,,regs->r10,,regs->r8,,regs->r9)

#define __X64_SYS_STUBx(x, name, ...)					\
	long __x64_sys##name(const struct pt_regs *regs);		\
	long __x64_sys##name(const struct pt_regs *regs)		\
	{								\
		return __se_sys##name(SC_X86_64_REGS_TO_ARGS(x, __VA_ARGS__)); \
	}

#define __SYSCALL_DEFINEx(x, name, ...)					\
	static long __se_sys##name(__MAP(x,__SC_LONG,__VA_ARGS__));	\
	static inline long __do_sys##name(__MAP(x,__SC_DECL,__VA_ARGS__));\
	__X64_SYS_STUBx(x, name, __VA_ARGS__)				\
	static long __se_sys##name(__MAP(x,__SC_LONG,__VA_ARGS__))	\
	{								\
		long ret = __do_sys##name(__MAP(x,__SC_CAST,__VA_ARGS__));\
		__MAP(x,__SC_TEST,__VA_ARGS__);				\
		__PROTECT(x, ret,__MAP(x,__SC_ARGS,__VA_ARGS__));	\
		return ret;						\
	}								\
	static inline long __do_sys##name(__MAP(x,__SC_DECL,__VA_ARGS__))

#define SYSCALL_DEFINE0(sname)						\
	SYSCALL_METADATA(_##sname, 0);					\
	static long __do_sys_##sname(const struct pt_regs *__unused);	\
	long __x64_sys_##sname(const struct pt_regs *regs);		\
	long __x64_sys_##sname(const struct pt_regs *regs)		\
	{								\
		return __do_sys_##sname(regs);				\
	}								\
	static long __do_sys_##sname(const struct pt_regs *__unused)

#define COND_SYSCALL(name)						\
	__weak long __x64_sys_##name(const struct pt_regs *__unused);	\
	__weak long __x64_sys_##name(const struct pt_regs *__unused)	\
	{								\
		return sys_ni_syscall();				\
	}

/* (no compat system calls yet: ia32 comes later) */
#define COND_SYSCALL_COMPAT(name)

#endif
