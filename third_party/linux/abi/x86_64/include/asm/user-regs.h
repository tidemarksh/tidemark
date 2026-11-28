/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * x86-64's user registers, in the order of x86's own struct pt_regs and of
 * ptrace's struct user_regs_struct (arch/x86/include/asm/ptrace.h,
 * arch/x86/include/asm/user_64.h).
 */
#ifndef _ASM_WASM_X86_64_USER_REGS_H
#define _ASM_WASM_X86_64_USER_REGS_H

struct pt_regs {
	unsigned long r15;
	unsigned long r14;
	unsigned long r13;
	unsigned long r12;
	unsigned long bp;
	unsigned long bx;
	unsigned long r11;
	unsigned long r10;
	unsigned long r9;
	unsigned long r8;
	unsigned long ax;
	unsigned long cx;
	unsigned long dx;
	unsigned long si;
	unsigned long di;
	/* the system call's number (ax is its result) */
	unsigned long orig_ax;
	unsigned long ip;
	unsigned long cs;
	unsigned long flags;
	unsigned long sp;
	unsigned long ss;
};

/* as x86's: the privilege of the code segment */
#define user_mode(regs)			(((regs)->cs & 3) == 3)
/* the kernel's: empty (CS 0, not user mode: arch/wasm/kernel/irq.c, process.c) */
#define WASM_KERNEL_REGS		{ }

/* (functions, as x86's: Linux passes them a void * too, as audit does) */
static inline unsigned long instruction_pointer(struct pt_regs *regs)
{
	return regs->ip;
}

static inline unsigned long user_stack_pointer(struct pt_regs *regs)
{
	return regs->sp;
}

static inline long regs_return_value(struct pt_regs *regs)
{
	return regs->ax;
}

/* the selectors of 64-bit user code and data (x86's __USER_CS, __USER_DS) */
#define WASM_USER_CS	0x33
#define WASM_USER_DS	0x2b
/* RFLAGS: interrupts on (IF), the always-one bit */
#define WASM_USER_FLAGS	0x202

/* a new program: its registers cleared (as x86's ELF_PLAT_INIT), entry and stack */
static inline void start_thread(struct pt_regs *regs, unsigned long ip,
				unsigned long sp)
{
	*regs = (struct pt_regs) {
		.ip = ip,
		.sp = sp,
		.cs = WASM_USER_CS,
		.ss = WASM_USER_DS,
		.flags = WASM_USER_FLAGS,
	};
}

/* x86-64's user address space: 47 bits, the last page left out (as x86) */
#define TASK_SIZE_MAX	((1UL << 47) - 4096)
#ifdef CONFIG_IA32_EMULATION
/* a 32-bit program's (x86's IA32_PAGE_OFFSET) */
#define TASK_SIZE_32	0xffffe000UL
#endif

#endif
