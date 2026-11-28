/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * AArch64's user registers, as arm64's kernel keeps them (struct pt_regs,
 * arch/arm64/include/asm/ptrace.h): ptrace's user_pt_regs (X0..X30, SP, PC,
 * PSTATE), which the engine runs a program on in place, then the system
 * call's first argument and number.
 */
#ifndef _ASM_WASM_AARCH64_USER_REGS_H
#define _ASM_WASM_AARCH64_USER_REGS_H

struct pt_regs {
	union {
		struct user_pt_regs user_regs;
		struct {
			u64 regs[31];
			u64 sp;
			u64 pc;
			u64 pstate;
		};
	};
	/* x0 as the system call found it (its result goes to regs[0]) */
	u64 orig_x0;
	/* the system call's number (-1: none) */
	s64 syscallno;
};

/* as arm64's: the mode in PSTATE (EL0t) */
#define user_mode(regs)	(((regs)->pstate & PSR_MODE_MASK) == PSR_MODE_EL0t)
/* the kernel's: EL1h, not user mode (arch/wasm/kernel/irq.c, process.c) */
#define WASM_KERNEL_REGS	{ .pstate = PSR_MODE_EL1h, .syscallno = -1 }

static inline unsigned long instruction_pointer(struct pt_regs *regs)
{
	return regs->pc;
}

static inline unsigned long user_stack_pointer(struct pt_regs *regs)
{
	return regs->sp;
}

static inline long regs_return_value(struct pt_regs *regs)
{
	return regs->regs[0];
}

/* a new program: its registers cleared, at EL0, entry and stack (as arm64's start_thread) */
static inline void start_thread(struct pt_regs *regs, unsigned long pc,
				unsigned long sp)
{
	*regs = (struct pt_regs) {
		.pc = pc,
		.sp = sp,
		.pstate = PSR_MODE_EL0t,
		.syscallno = -1,
	};
}

/* AArch64's user address space: 48 bits (TCR_EL1.T0SZ 16, as arm64 with VA_BITS 48) */
#define TASK_SIZE_MAX	(1UL << 48)

#endif
