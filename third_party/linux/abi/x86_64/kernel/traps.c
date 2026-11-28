// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's exceptions in user mode, which the engine left the program at
 * (rip the faulting instruction, as the processor pushes it): what
 * arch/x86/kernel/traps.c does for one taken in user mode, and the page fault
 * (arch/x86/mm/fault.c), whose x86 error code says the access.
 */
#include <linux/entry-common.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <asm/fault.h>
#include <asm/syscall.h>
#include <asm/traps-isa.h>

/* the error code of a page fault (Intel SDM vol. 3, 4.7) */
#define X86_PF_PROT	(1UL << 0)
#define X86_PF_WRITE	(1UL << 1)
#define X86_PF_USER	(1UL << 2)
#define X86_PF_INSTR	(1UL << 4)

/* (as x86's set_signal_archinfo: the frame's trapno, err and cr2) */
void wasm_isa_fault_info(unsigned long addr, unsigned int access)
{
	struct wasm_isa_thread *t = &current->thread.isa;

	t->trap_nr = X86_TRAP_PF;
	t->error_code = X86_PF_USER |
		(access & WASM_FAULT_PRESENT ? X86_PF_PROT : 0) |
		(access & WASM_FAULT_WRITE ? X86_PF_WRITE : 0) |
		(access & WASM_FAULT_EXEC ? X86_PF_INSTR : 0);
	t->cr2 = addr;
}

static void trap_signal(struct pt_regs *regs, int vector, long error_code,
			int signo, int sicode, void __user *addr)
{
	current->thread.isa.trap_nr = vector;
	current->thread.isa.error_code = error_code;
	if (sicode)
		force_sig_fault(signo, sicode, addr);
	else
		force_sig(signo);
}

/*
 * Exception `vector` (X86_TRAP_*) with its error code (0 if it has none) and,
 * for a page fault, the address. Back to user mode after it (a signal, if one
 * is due, is delivered on the way).
 */
/* (tm_cpu_x86_64::user::SOFT_INT: INT n, INT3 or INTO, and the instruction's length) */
#define WASM_SOFT_INT	(1UL << 63)

void wasm_isa_exception(struct pt_regs *regs, int vector, long error_code,
			unsigned long addr)
{
	void __user *ip = (void __user *)regs->ip;
	irqentry_state_t state;

#ifdef CONFIG_IA32_EMULATION
	/* int 0x80: a 32-bit system call (from any program, as on x86-64), after the instruction */
	if (((unsigned long)error_code & WASM_SOFT_INT) && vector == 0x80) {
		wasm_isa_ia32_syscall(regs);
		return;
	}
#endif
	state = irqentry_enter(regs);

	/*
	 * A software interrupt: as x86's IDT, where user mode may use the gates
	 * of INT3 and INTO only; INT n through another is #GP at the instruction,
	 * whose error code names the gate.
	 */
	if ((unsigned long)error_code & WASM_SOFT_INT) {
		if (vector != X86_TRAP_BP && vector != X86_TRAP_OF) {
			regs->ip -= (unsigned long)error_code & 0xff;
			error_code = vector * 8 + 2;
			vector = X86_TRAP_GP;
		} else {
			error_code = 0;
		}
	}

	switch (vector) {
	case X86_TRAP_PF:
		local_irq_enable();
		wasm_user_fault(regs, addr,
			(error_code & X86_PF_PROT ? WASM_FAULT_PRESENT : 0) |
			(error_code & X86_PF_WRITE ? WASM_FAULT_WRITE : 0) |
			(error_code & X86_PF_INSTR ? WASM_FAULT_EXEC : 0));
		local_irq_disable();
		break;
	case X86_TRAP_DE:
		trap_signal(regs, vector, error_code, SIGFPE, FPE_INTDIV, ip);
		break;
	case X86_TRAP_DB:
		trap_signal(regs, vector, error_code, SIGTRAP, TRAP_TRACE, ip);
		break;
	case X86_TRAP_BP:
		/* int3: rip is after it, as the processor leaves it */
		trap_signal(regs, vector, error_code, SIGTRAP, SI_KERNEL, NULL);
		break;
	case X86_TRAP_OF:
	case X86_TRAP_BR:
		trap_signal(regs, vector, error_code, SIGSEGV, 0, NULL);
		break;
	case X86_TRAP_UD:
		trap_signal(regs, vector, error_code, SIGILL, ILL_ILLOPN, ip);
		break;
	case X86_TRAP_MF:
	case X86_TRAP_XF:
		/* (the precise FPE_ code comes with the FPU state's exceptions) */
		trap_signal(regs, vector, error_code, SIGFPE, FPE_FLTINV, ip);
		break;
	case X86_TRAP_AC:
		trap_signal(regs, vector, error_code, SIGBUS, BUS_ADRALN, ip);
		break;
	case X86_TRAP_GP:
	case X86_TRAP_SS:
	case X86_TRAP_NP:
	default:
		/* (as x86's do_general_protection for user mode) */
		trap_signal(regs, vector, error_code, SIGSEGV, 0, NULL);
		break;
	}
	irqentry_exit(regs, state);
}
