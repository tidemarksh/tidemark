/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A task's user registers (struct pt_regs, at the top of its kernel stack), in
 * the order of its instruction set (asm/user-regs.h). Only user code has
 * registers: the kernel's own code is wasm, which nothing interrupts, so every
 * pt_regs is one of user mode.
 */
#ifndef _ASM_WASM_PTRACE_H
#define _ASM_WASM_PTRACE_H

#include <uapi/asm/ptrace.h>

#ifndef __ASSEMBLY__

#include <asm/user-regs.h>

#define user_mode(regs)			(1)
#define current_pt_regs()		task_pt_regs(current)
#define profile_pc(regs)		instruction_pointer(regs)

static inline int regs_irqs_disabled(struct pt_regs *regs)
{
	return 0;
}

#endif /* !__ASSEMBLY__ */

#endif
