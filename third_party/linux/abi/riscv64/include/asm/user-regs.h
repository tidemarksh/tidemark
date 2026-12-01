/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * RISC-V's user registers, as riscv's kernel keeps them (struct pt_regs,
 * arch/riscv/include/asm/ptrace.h): ptrace's user_regs_struct (pc, x1..x31),
 * which the engine runs a program on in place, then sstatus (its SPP: the
 * mode), the last exception's stval and scause, and the system call's first
 * argument and number.
 */
#ifndef _ASM_WASM_RISCV64_USER_REGS_H
#define _ASM_WASM_RISCV64_USER_REGS_H

struct pt_regs {
	union {
		struct user_regs_struct user_regs;
		struct {
			unsigned long epc, ra, sp, gp, tp, t0, t1, t2, s0, s1;
			unsigned long a0, a1, a2, a3, a4, a5, a6, a7;
			unsigned long s2, s3, s4, s5, s6, s7, s8, s9, s10, s11;
			unsigned long t3, t4, t5, t6;
		};
	};
	unsigned long status;
	unsigned long badaddr;
	unsigned long cause;
	/* a0 as the system call found it (its result goes to a0) */
	unsigned long orig_a0;
	/* the system call's number (-1: none) */
	long syscallno;
};

/* (riscv's kernel has them, not its uapi: the generic entry's ptrace takes them) */
#define PTRACE_SYSEMU			0x1f
#define PTRACE_SYSEMU_SINGLESTEP	0x20

/* sstatus.SPP: the mode the exception came from (S) */
#define SR_PP		(1UL << 8)
/* as riscv's: the mode in sstatus */
#define user_mode(regs)	(((regs)->status & SR_PP) == 0)
/* the kernel's: S-mode, not user mode (arch/wasm/kernel/irq.c, process.c) */
#define WASM_KERNEL_REGS	{ .status = SR_PP, .syscallno = -1 }

static inline unsigned long instruction_pointer(struct pt_regs *regs)
{
	return regs->epc;
}

static inline unsigned long user_stack_pointer(struct pt_regs *regs)
{
	return regs->sp;
}

static inline long regs_return_value(struct pt_regs *regs)
{
	return regs->a0;
}

/* a new program: its registers cleared, at U-mode, entry and stack (as riscv's start_thread) */
static inline void start_thread(struct pt_regs *regs, unsigned long pc,
				unsigned long sp)
{
	*regs = (struct pt_regs) {
		.epc = pc,
		.sp = sp,
		.syscallno = -1,
	};
}

/* RISC-V's user address space with Sv48: the lower half, 47 bits (as riscv's TASK_SIZE_64 with 4 levels) */
#define TASK_SIZE_MAX	(1UL << 47)

#endif
