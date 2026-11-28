/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A system call of x86-64's user ABI as the kernel sees it in the user
 * registers: the number in rax, the arguments in rdi, rsi, rdx, r10, r8, r9,
 * the result in rax (arch/x86/include/asm/syscall.h, the 64-bit case).
 */
#ifndef _ASM_WASM_X86_64_SYSCALL_H
#define _ASM_WASM_X86_64_SYSCALL_H

#include <uapi/linux/audit.h>
#include <linux/sched.h>
#include <linux/err.h>
#include <asm/ptrace.h>

static inline int syscall_get_nr(struct task_struct *task, struct pt_regs *regs)
{
	return regs->orig_ax;
}

static inline void syscall_set_nr(struct task_struct *task,
				  struct pt_regs *regs, int nr)
{
	regs->orig_ax = nr;
}

static inline void syscall_rollback(struct task_struct *task,
				    struct pt_regs *regs)
{
	regs->ax = regs->orig_ax;
}

/* (a 32-bit program's are 32 bits: x86's TS_COMPAT) */
static inline bool wasm_ia32_task(struct task_struct *task)
{
	return IS_ENABLED(CONFIG_IA32_EMULATION) &&
	       (task_thread_info(task)->status & 0x0002);
}

static inline long syscall_get_error(struct task_struct *task,
				     struct pt_regs *regs)
{
	long error = regs->ax;

	if (wasm_ia32_task(task))
		error = (long)(int)error;
	return IS_ERR_VALUE(error) ? error : 0;
}

static inline long syscall_get_return_value(struct task_struct *task,
					    struct pt_regs *regs)
{
	return regs->ax;
}

static inline void syscall_set_return_value(struct task_struct *task,
					    struct pt_regs *regs,
					    int error, long val)
{
	regs->ax = error ? (long)error : val;
}

static inline void syscall_get_arguments(struct task_struct *task,
					 struct pt_regs *regs,
					 unsigned long *args)
{
	if (wasm_ia32_task(task)) {
		args[0] = (u32)regs->bx;
		args[1] = (u32)regs->cx;
		args[2] = (u32)regs->dx;
		args[3] = (u32)regs->si;
		args[4] = (u32)regs->di;
		args[5] = (u32)regs->bp;
		return;
	}
	args[0] = regs->di;
	args[1] = regs->si;
	args[2] = regs->dx;
	args[3] = regs->r10;
	args[4] = regs->r8;
	args[5] = regs->r9;
}

static inline void syscall_set_arguments(struct task_struct *task,
					 struct pt_regs *regs,
					 const unsigned long *args)
{
	if (wasm_ia32_task(task)) {
		regs->bx = args[0];
		regs->cx = args[1];
		regs->dx = args[2];
		regs->si = args[3];
		regs->di = args[4];
		regs->bp = args[5];
		return;
	}
	regs->di = args[0];
	regs->si = args[1];
	regs->dx = args[2];
	regs->r10 = args[3];
	regs->r8 = args[4];
	regs->r9 = args[5];
}

static inline int syscall_get_arch(struct task_struct *task)
{
	return wasm_ia32_task(task) ? AUDIT_ARCH_I386 : AUDIT_ARCH_X86_64;
}

/* a 32-bit program's system call (int 0x80: kernel/ia32.c) */
void wasm_isa_ia32_syscall(struct pt_regs *regs);

#endif
