// SPDX-License-Identifier: GPL-2.0-only
/* AArch64's part of a task (as arch/arm64/kernel/process.c, for EL0 only). */
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <asm/processor.h>

void wasm_fpu_sync(struct task_struct *t);

/* a forked process or thread: the parent's registers, 0 for its fork's result, its TLS */
void wasm_isa_copy_thread(struct task_struct *p, struct pt_regs *regs,
			  const struct pt_regs *parent,
			  const struct kernel_clone_args *args)
{
	*regs = *parent;
	regs->regs[0] = 0;
	if (args->stack)
		regs->sp = args->stack;
	/* (the parent's FPU as its program has it; the child's program loads it) */
	wasm_fpu_sync(current);
	p->thread.isa = current->thread.isa;
	p->thread.isa.fpu_changed = true;
	if (args->flags & CLONE_SETTLS)
		p->thread.isa.tpidr = args->tls;
}

/* a new program (exec): no TLS, the FPU cleared (arm64's tls_thread_flush, fpsimd_flush_thread) */
void wasm_isa_flush_thread(struct task_struct *p)
{
	p->thread.isa.tpidr = 0;
	p->thread.isa.tpidrro = 0;
	p->thread.isa.esr = 0;
	p->thread.isa.fault_address = 0;
	p->thread.isa.fault_code = 0;
	wasm_isa_new_state(p);
}

void wasm_isa_show_regs(struct pt_regs *regs)
{
	int i;

	printk(KERN_DEFAULT "pc : %016llx lr : %016llx sp : %016llx pstate: %08llx\n",
	       regs->pc, regs->regs[30], regs->sp, regs->pstate);
	for (i = 29; i >= 1; i -= 2)
		printk(KERN_DEFAULT "x%-2d: %016llx x%-2d: %016llx\n",
		       i, regs->regs[i], i - 1, regs->regs[i - 1]);
}
