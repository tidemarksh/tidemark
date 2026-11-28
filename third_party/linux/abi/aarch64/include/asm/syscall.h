/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * AArch64's system calls as the kernel's common code sees them
 * (arch/arm64/include/asm/syscall.h): the number in x8 (kept in syscallno),
 * the arguments in x0..x5 (x0 as it came, orig_x0), the result in x0.
 */
#ifndef _ASM_WASM_AARCH64_SYSCALL_H
#define _ASM_WASM_AARCH64_SYSCALL_H

#include <uapi/linux/audit.h>
#include <linux/sched.h>
#include <linux/err.h>
#include <asm/ptrace.h>

static inline int syscall_get_nr(struct task_struct *task, struct pt_regs *regs)
{
	return regs->syscallno;
}

/*
 * (arm64's also sets x0 to -ENOSYS when the number becomes -1; here every
 * exception and interrupt marks itself so, arch/wasm/kernel/entry.c, and a
 * skipped call's result is what seccomp or the tracer gave)
 */
static inline void syscall_set_nr(struct task_struct *task,
				  struct pt_regs *regs, int nr)
{
	regs->syscallno = nr;
}

static inline void syscall_rollback(struct task_struct *task,
				    struct pt_regs *regs)
{
	regs->regs[0] = regs->orig_x0;
}

static inline long syscall_get_error(struct task_struct *task,
				     struct pt_regs *regs)
{
	unsigned long error = regs->regs[0];

	return IS_ERR_VALUE(error) ? error : 0;
}

static inline long syscall_get_return_value(struct task_struct *task,
					    struct pt_regs *regs)
{
	return regs->regs[0];
}

static inline void syscall_set_return_value(struct task_struct *task,
					    struct pt_regs *regs,
					    int error, long val)
{
	regs->regs[0] = error ? (long)error : val;
}

static inline void syscall_get_arguments(struct task_struct *task,
					 struct pt_regs *regs,
					 unsigned long *args)
{
	args[0] = regs->orig_x0;
	memcpy(&args[1], &regs->regs[1], 5 * sizeof(args[0]));
}

static inline void syscall_set_arguments(struct task_struct *task,
					 struct pt_regs *regs,
					 const unsigned long *args)
{
	regs->regs[0] = regs->orig_x0 = args[0];
	memcpy(&regs->regs[1], &args[1], 5 * sizeof(args[0]));
}

static inline int syscall_get_arch(struct task_struct *task)
{
	return AUDIT_ARCH_AARCH64;
}

#endif
