// SPDX-License-Identifier: GPL-2.0-only
/* x86-64's part of a task (as arch/x86/kernel/process_64.c, for user mode only). */
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <asm/processor.h>
#include <asm/compat.h>
#include <asm/ldt.h>

void wasm_fpu_sync(struct task_struct *t);
int wasm_ia32_set_tls(struct task_struct *p, int idx,
		      struct user_desc __user *u_info, int can_allocate);

/* a forked process or thread: the parent's registers, 0 for its fork's result */
void wasm_isa_copy_thread(struct task_struct *p, struct pt_regs *regs,
			  const struct pt_regs *parent,
			  const struct kernel_clone_args *args)
{
	*regs = *parent;
	regs->ax = 0;
	if (args->stack)
		regs->sp = args->stack;
	/* (the parent's FPU as its program has it; the child's program loads it) */
	wasm_fpu_sync(current);
	p->thread.isa = current->thread.isa;
	p->thread.isa.fpu_changed = true;
	if (args->flags & CLONE_SETTLS) {
#ifdef CONFIG_IA32_EMULATION
		/* a 32-bit program's: a user_desc for its TLS (as x86's do_set_thread_area) */
		if (task_thread_info(current)->status & TS_COMPAT) {
			wasm_ia32_set_tls(p, -1, (struct user_desc __user *)args->tls, 0);
			return;
		}
#endif
		p->thread.isa.fs_base = args->tls;
		p->thread.isa.fsindex = 0;
	}
}

/* a new program (exec): its processor as just started, no FS or GS base */
void wasm_isa_flush_thread(struct task_struct *p)
{
	p->thread.isa.fs_base = 0;
	p->thread.isa.gs_base = 0;
	p->thread.isa.ds = p->thread.isa.es = 0;
	p->thread.isa.fsindex = p->thread.isa.gsindex = 0;
	memset(p->thread.isa.tls_array, 0, sizeof(p->thread.isa.tls_array));
	wasm_isa_new_state(p);
}

void wasm_isa_show_regs(struct pt_regs *regs)
{
	printk(KERN_DEFAULT "RIP: %04lx:%016lx RSP: %04lx:%016lx EFLAGS: %08lx\n",
		   regs->cs, regs->ip, regs->ss, regs->sp, regs->flags);
	printk(KERN_DEFAULT "RAX: %016lx RBX: %016lx RCX: %016lx\n", regs->ax, regs->bx, regs->cx);
	printk(KERN_DEFAULT "RDX: %016lx RSI: %016lx RDI: %016lx\n", regs->dx, regs->si, regs->di);
	printk(KERN_DEFAULT "RBP: %016lx R08: %016lx R09: %016lx\n", regs->bp, regs->r8, regs->r9);
	printk(KERN_DEFAULT "R10: %016lx R11: %016lx R12: %016lx\n", regs->r10, regs->r11, regs->r12);
	printk(KERN_DEFAULT "R13: %016lx R14: %016lx R15: %016lx\n", regs->r13, regs->r14, regs->r15);
}
