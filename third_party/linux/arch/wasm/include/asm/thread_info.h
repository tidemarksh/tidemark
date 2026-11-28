/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_THREAD_INFO_H
#define _ASM_WASM_THREAD_INFO_H

#include <asm/page.h>

/*
 * A task's kernel stack is C's stack, in linear memory (wasm's own call stack
 * is the browser's, one for each task: the task switch keeps it).
 */
#define THREAD_SIZE_ORDER	2
#define THREAD_SIZE		(PAGE_SIZE << THREAD_SIZE_ORDER)

#ifndef __ASSEMBLY__

struct thread_info {
	unsigned long		flags;		/* TIF_* */
	unsigned long		syscall_work;	/* SYSCALL_WORK_* */
	int			preempt_count;
	int			cpu;
};

#define INIT_THREAD_INFO(tsk)			\
{						\
	.flags		= 0,			\
	.preempt_count	= INIT_PREEMPT_COUNT,	\
}

#endif /* !__ASSEMBLY__ */

#include <asm-generic/thread_info_tif.h>

#endif
