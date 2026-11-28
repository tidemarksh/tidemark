// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's signal frames (arch/x86/kernel/signal_64.c). Not yet: the frame
 * holds the FPU's state, whose way between the engine and the kernel is to be
 * decided (design/user-ja.md 11). Until then, a return from a signal handler
 * is a bad frame, as x86's rt_sigreturn takes it: SIGSEGV.
 */
#include <linux/sched/signal.h>
#include <linux/syscalls.h>

SYSCALL_DEFINE0(rt_sigreturn)
{
	force_sig(SIGSEGV);
	return 0;
}
