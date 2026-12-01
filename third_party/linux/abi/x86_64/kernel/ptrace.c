// SPDX-License-Identifier: GPL-2.0-only
/*
 * ptrace: Linux's own requests (peek, poke, options, signals). x86's that read
 * and write the registers (PTRACE_GETREGS, GETFPREGS, regsets:
 * arch/x86/kernel/ptrace.c) come with the FPU state's way: they read and
 * write what it keeps.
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
