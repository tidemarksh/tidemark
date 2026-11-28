/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A task's user registers (struct pt_regs, at the top of its kernel stack), in
 * the order of its instruction set (asm/user-regs.h). The kernel's own code is
 * wasm and has no registers: an interrupt taken in the kernel has empty ones
 * (kernel/irq.c), which user_mode() tells apart.
 */
#ifndef _ASM_WASM_PTRACE_H
#define _ASM_WASM_PTRACE_H

#include <uapi/asm/ptrace.h>

#ifndef __ASSEMBLY__

#include <asm/user-regs.h>

/*
 * (user_mode(regs): the instruction set's, asm/user-regs.h, which also gives
 * WASM_KERNEL_REGS, the registers of the kernel's interrupts and threads)
 */
#define current_pt_regs()		task_pt_regs(current)
#define profile_pc(regs)		instruction_pointer(regs)

static inline int regs_irqs_disabled(struct pt_regs *regs)
{
	return 0;
}

#endif /* !__ASSEMBLY__ */

#endif
