// SPDX-License-Identifier: GPL-2.0-only
/*
 * Tasks. A task's kernel side is a wasm stack (the browser's) and a C stack
 * (in memory: its kernel stack, with its user registers at the top). A switch
 * keeps the C stack pointer and asks the page to suspend this wasm stack and
 * go on with the next task's (JavaScript Promise Integration).
 */
#include <linux/printk.h>
#include <linux/reboot.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/string.h>
#include <asm/switch_to.h>
#include <asm/wasm.h>

struct task_struct *__switch_to(struct task_struct *prev,
				struct task_struct *next)
{
	struct task_struct *last;

	prev->thread.sp = wasm_get_stack_pointer();
	last = wasm_host_switch_task(prev, next);
	/* this CPU runs prev again */
	wasm_set_stack_pointer(prev->thread.sp);
	wasm_set_current(prev);
	return last;
}

int copy_thread(struct task_struct *p, const struct kernel_clone_args *args)
{
	struct pt_regs *regs = task_pt_regs(p);

	p->thread.fn = args->fn;
	p->thread.fn_arg = args->fn_arg;
	if (args->fn)
		memset(regs, 0, sizeof(*regs));
	else
		wasm_isa_copy_thread(p, regs, current_pt_regs(), args);
	/* the new task's C stack starts below its user registers */
	p->thread.sp = (unsigned long)regs;
	return 0;
}

void flush_thread(void)
{
	wasm_isa_flush_thread(current);
}

unsigned long __get_wchan(struct task_struct *p)
{
	return 0;
}

void show_regs(struct pt_regs *regs)
{
	show_regs_print_info(KERN_DEFAULT);
	wasm_isa_show_regs(regs);
}

/* only the task that runs has a wasm stack to read */
void show_stack(struct task_struct *task, unsigned long *sp,
		const char *loglvl)
{
	if (!task || task == current)
		wasm_host_stack_trace();
	else
		printk("%s(the stack of a task that does not run is not shown)\n",
		       loglvl);
}

void machine_restart(char *cmd)
{
	wasm_host_stop(2);
	unreachable();
}

void machine_halt(void)
{
	wasm_host_stop(1);
	unreachable();
}

void machine_power_off(void)
{
	wasm_host_stop(0);
	unreachable();
}
