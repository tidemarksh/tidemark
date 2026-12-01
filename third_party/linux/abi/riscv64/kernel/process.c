// SPDX-License-Identifier: GPL-2.0-only
/* RISC-V's part of a task (as arch/riscv/kernel/process.c, for U-mode only). */
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <asm/processor.h>

void wasm_fpu_sync(struct task_struct *t);

/* a forked process or thread: the parent's registers, 0 for its fork's result, its TLS (tp) */
void wasm_isa_copy_thread(struct task_struct *p, struct pt_regs *regs,
			  const struct pt_regs *parent,
			  const struct kernel_clone_args *args)
{
	*regs = *parent;
	regs->a0 = 0;
	if (args->stack)
		regs->sp = args->stack;
	if (args->flags & CLONE_SETTLS)
		regs->tp = args->tls;
	/* (the parent's units as its program has them; the child's program loads them) */
	wasm_fpu_sync(current);
	p->thread.isa = current->thread.isa;
	p->thread.isa.fpu_changed = true;
}

/* a new program (exec): the units cleared (riscv's flush_thread) */
void wasm_isa_flush_thread(struct task_struct *p)
{
	p->thread.isa.cause = 0;
	p->thread.isa.badaddr = 0;
	wasm_isa_new_state(p);
}

void wasm_isa_show_regs(struct pt_regs *regs)
{
	printk(KERN_DEFAULT "epc : %016lx ra : %016lx sp : %016lx\n",
	       regs->epc, regs->ra, regs->sp);
	printk(KERN_DEFAULT " gp : %016lx tp : %016lx t0 : %016lx\n",
	       regs->gp, regs->tp, regs->t0);
	printk(KERN_DEFAULT " t1 : %016lx t2 : %016lx s0 : %016lx\n",
	       regs->t1, regs->t2, regs->s0);
	printk(KERN_DEFAULT " s1 : %016lx a0 : %016lx a1 : %016lx\n",
	       regs->s1, regs->a0, regs->a1);
	printk(KERN_DEFAULT " a2 : %016lx a3 : %016lx a4 : %016lx\n",
	       regs->a2, regs->a3, regs->a4);
	printk(KERN_DEFAULT " a5 : %016lx a6 : %016lx a7 : %016lx\n",
	       regs->a5, regs->a6, regs->a7);
	printk(KERN_DEFAULT " s2 : %016lx s3 : %016lx s4 : %016lx\n",
	       regs->s2, regs->s3, regs->s4);
	printk(KERN_DEFAULT " s5 : %016lx s6 : %016lx s7 : %016lx\n",
	       regs->s5, regs->s6, regs->s7);
	printk(KERN_DEFAULT " s8 : %016lx s9 : %016lx s10: %016lx\n",
	       regs->s8, regs->s9, regs->s10);
	printk(KERN_DEFAULT " s11: %016lx t3 : %016lx t4 : %016lx\n",
	       regs->s11, regs->t3, regs->t4);
	printk(KERN_DEFAULT " t5 : %016lx t6 : %016lx\n", regs->t5, regs->t6);
}
