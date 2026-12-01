// SPDX-License-Identifier: GPL-2.0-only
/*
 * ptrace: Linux's own requests (peek, poke, options, signals), as
 * ptrace_request makes them. Those that read and write a program's
 * registers (regsets: arch/riscv/kernel/ptrace.c) are not here: this
 * kernel has no user_regset view.
 */
#include <linux/ptrace.h>
#include <linux/sched.h>

long arch_ptrace(struct task_struct *child, long request, unsigned long addr,
		 unsigned long data)
{
	return ptrace_request(child, request, addr, data);
}

void ptrace_disable(struct task_struct *child)
{
}
