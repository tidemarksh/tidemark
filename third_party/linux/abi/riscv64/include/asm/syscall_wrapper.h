/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * RISC-V's system calls take the user registers: each SYSCALL_DEFINE makes
 * __riscv_sys_<name>(const struct pt_regs *), which takes its arguments from
 * orig_a0 and a1..a5, as arch/riscv/include/asm/syscall_wrapper.h does. Every entry of the
 * table has that one type, which wasm needs: a call through a table of
 * functions traps if the type differs. (No aliases: a function calls the next
 * instead.)
 */
#ifndef _ASM_WASM_RISCV64_SYSCALL_WRAPPER_H
#define _ASM_WASM_RISCV64_SYSCALL_WRAPPER_H

#include <asm/ptrace.h>

extern long __riscv_sys_ni_syscall(const struct pt_regs *regs);
/* (linux/syscalls.h declares the sys_* functions only without a wrapper) */
asmlinkage long sys_ni_syscall(void);

#define SC_RISCV_REGS_TO_ARGS(x, ...)					\
	__MAP(x,__SC_ARGS						\
	      ,,regs->orig_a0,,regs->a1,,regs->a2			\
	      ,,regs->a3,,regs->a4,,regs->a5)

#define __SYSCALL_DEFINEx(x, name, ...)					\
	static long __se_sys##name(__MAP(x,__SC_LONG,__VA_ARGS__));	\
	static inline long __do_sys##name(__MAP(x,__SC_DECL,__VA_ARGS__));\
	long __riscv_sys##name(const struct pt_regs *regs);		\
	long __riscv_sys##name(const struct pt_regs *regs)		\
	{								\
		return __se_sys##name(SC_RISCV_REGS_TO_ARGS(x,__VA_ARGS__));\
	}								\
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
	long __riscv_sys_##sname(const struct pt_regs *regs);		\
	long __riscv_sys_##sname(const struct pt_regs *regs)		\
	{								\
		return __do_sys_##sname(regs);				\
	}								\
	static long __do_sys_##sname(const struct pt_regs *__unused)

#define COND_SYSCALL(name)						\
	__weak long __riscv_sys_##name(const struct pt_regs *__unused);	\
	__weak long __riscv_sys_##name(const struct pt_regs *__unused)	\
	{								\
		return sys_ni_syscall();				\
	}

/* (no compat system calls: no 32-bit programs) */
#define COND_SYSCALL_COMPAT(name)

#endif
