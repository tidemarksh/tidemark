// SPDX-License-Identifier: GPL-2.0-only
/*
 * AArch64's exceptions at EL0, which the engine left the program at (PC where
 * the exception's ELR would be: the faulting instruction), with their
 * syndrome (ESR) and address (FAR): what arm64's el0t_64_sync_handler does
 * for each class (arch/arm64/kernel/entry-common.c, traps.c, mm/fault.c), the
 * page faults through Linux's fault handling.
 */
#include <linux/entry-common.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <asm/fault.h>
#include <asm/traps-isa.h>

/* (as arm64's set_thread_esr: what the fault's signal frame says) */
void wasm_isa_fault_info(unsigned long addr, unsigned int access)
{
	struct wasm_isa_thread *t = &current->thread.isa;

	t->fault_address = addr;
	t->fault_code = t->esr;
}

static void trap_signal(struct pt_regs *regs, unsigned long esr, int signo,
			int sicode, unsigned long addr)
{
	current->thread.isa.fault_address = 0;
	current->thread.isa.fault_code = esr;
	force_sig_fault(signo, sicode, (void __user *)addr);
}

/* a data or instruction abort: a page fault, or a fault the page cannot fix */
static void user_abort(struct pt_regs *regs, bool fetch, unsigned long esr,
		  unsigned long far)
{
	unsigned int fsc = ESR_ELx_FSC(esr), access = 0;

	switch (ESR_ELx_FSC_TYPE(fsc)) {
	case ESR_ELx_FSC_PERM:
		access |= WASM_FAULT_PRESENT;
		fallthrough;
	case ESR_ELx_FSC_ADDRSZ:
	case ESR_ELx_FSC_FAULT:
	case ESR_ELx_FSC_ACCESS:
		if (fetch)
			access |= WASM_FAULT_EXEC;
		/* (a cache maintenance instruction's abort reads, as arm64's is_write_abort) */
		else if ((esr & ESR_ELx_WNR) && !(esr & ESR_ELx_CM))
			access |= WASM_FAULT_WRITE;
		local_irq_enable();
		wasm_user_fault(regs, far, access);
		local_irq_disable();
		return;
	}
	if (fsc == ESR_ELx_FSC_ALIGN)
		trap_signal(regs, esr, SIGBUS, BUS_ADRALN, far);
	else
		/* (a synchronous external abort: nothing answers there, as arm64's do_sea) */
		trap_signal(regs, esr, SIGBUS, BUS_OBJERR, far);
}

void wasm_isa_exception(struct pt_regs *regs, int vector, long error_code,
			unsigned long addr)
{
	unsigned long esr = error_code;
	irqentry_state_t state = irqentry_enter(regs);

	current->thread.isa.esr = esr;
	switch (ESR_ELx_EC(esr)) {
	case ESR_ELx_EC_DABT_LOW:
		user_abort(regs, false, esr, addr);
		break;
	case ESR_ELx_EC_IABT_LOW:
		user_abort(regs, true, esr, addr);
		break;
	case ESR_ELx_EC_PC_ALIGN:
		trap_signal(regs, esr, SIGBUS, BUS_ADRALN, regs->pc);
		break;
	case ESR_ELx_EC_SP_ALIGN:
		trap_signal(regs, esr, SIGBUS, BUS_ADRALN, regs->sp);
		break;
	case ESR_ELx_EC_BRK64:
		trap_signal(regs, esr, SIGTRAP, TRAP_BRKPT, regs->pc);
		break;
	case ESR_ELx_EC_FP_EXC64:
		trap_signal(regs, esr, SIGFPE, FPE_FLTUNK, regs->pc);
		break;
	case ESR_ELx_EC_UNKNOWN:
	case ESR_ELx_EC_SYS64:
	case ESR_ELx_EC_ILL:
	default:
		/* (as arm64's do_el0_undef and bad_el0_sync) */
		trap_signal(regs, esr, SIGILL, ILL_ILLOPC, regs->pc);
		break;
	}
	irqentry_exit(regs, state);
}
