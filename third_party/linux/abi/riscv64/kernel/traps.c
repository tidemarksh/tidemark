// SPDX-License-Identifier: GPL-2.0-only
/*
 * RISC-V's exceptions at U-mode, which the engine left the program at (PC
 * where sepc would be: the faulting instruction), with their cause (scause)
 * and value (stval): what riscv's do_trap_* and do_page_fault do for each
 * cause (arch/riscv/kernel/traps.c, mm/fault.c), the page faults through
 * Linux's fault handling.
 */
#include <linux/entry-common.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <asm/fault.h>
#include <asm/traps-isa.h>

/* (what the fault's signal says: riscv's thread.bad_cause) */
void wasm_isa_fault_info(unsigned long addr, unsigned int access)
{
	current->thread.isa.badaddr = addr;
}

static void trap_signal(struct pt_regs *regs, int signo, int sicode,
			unsigned long addr)
{
	force_sig_fault(signo, sicode, (void __user *)addr);
}

void wasm_isa_exception(struct pt_regs *regs, int vector, long error_code,
			unsigned long addr)
{
	irqentry_state_t state = irqentry_enter(regs);
	unsigned int access = 0;

	current->thread.isa.cause = vector;
	regs->cause = vector;
	regs->badaddr = error_code;
	switch (vector) {
	case EXC_STORE_PAGE_FAULT:
		access |= WASM_FAULT_WRITE;
		fallthrough;
	case EXC_LOAD_PAGE_FAULT:
	case EXC_INST_PAGE_FAULT:
		if (vector == EXC_INST_PAGE_FAULT)
			access |= WASM_FAULT_EXEC;
		local_irq_enable();
		wasm_user_fault(regs, addr, access);
		local_irq_disable();
		break;
	case EXC_INST_MISALIGNED:
	case EXC_LOAD_MISALIGNED:
	case EXC_STORE_MISALIGNED:
		trap_signal(regs, SIGBUS, BUS_ADRALN, addr);
		break;
	/* (an access nothing answers: as riscv's do_trap_*_fault) */
	case EXC_INST_ACCESS:
	case EXC_LOAD_ACCESS:
	case EXC_STORE_ACCESS:
		trap_signal(regs, SIGSEGV, SEGV_ACCERR, addr);
		break;
	case EXC_BREAKPOINT:
		trap_signal(regs, SIGTRAP, TRAP_BRKPT, regs->epc);
		break;
	case EXC_INST_ILLEGAL:
	default:
		trap_signal(regs, SIGILL, ILL_ILLOPC, regs->epc);
		break;
	}
	irqentry_exit(regs, state);
}
