// SPDX-License-Identifier: GPL-2.0-only
/*
 * Tasks. A task's kernel side is a wasm stack (the browser's) and a C stack
 * (in memory: its kernel stack, with its user registers at the top). A switch
 * keeps the C stack pointer and asks the page to suspend this wasm stack and
 * go on with the next task's (JavaScript Promise Integration).
 */
#include <linux/entry-common.h>
#include <linux/printk.h>
#include <linux/reboot.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/string.h>
#include <asm/switch_to.h>
#include <asm/syscall.h>
#include <asm/wasm.h>

struct task_struct *__switch_to(struct task_struct *prev,
				struct task_struct *next)
{
	struct task_struct *last;

	prev->thread.sp = wasm_get_stack_pointer();
	last = wasm_host_switch_task(prev, next,
				     READ_ONCE(prev->__state) == TASK_DEAD);
	/* this CPU runs prev again */
	wasm_set_stack_pointer(prev->thread.sp);
	wasm_set_current(prev);
	return last;
}

/* where a task that has not run starts its C stack (kernel/cpu.S) */
unsigned long wasm_task_stack(struct task_struct *p)
{
	return p->thread.sp;
}

/*
 * A task's first run (kernel/cpu.S, on its own wasm stack): what the switch
 * that came to it would have finished, then a kernel thread's function, which
 * returns only when the thread has become a user process (kernel_execve), and
 * then user mode, as a forked process goes there at once.
 */
void wasm_task_entry(struct task_struct *last)
{
	struct pt_regs *regs = current_pt_regs();

	schedule_tail(last);
	if (current->thread.fn) {
		current->thread.fn(current->thread.fn_arg);
		syscall_set_return_value(current, regs, 0, 0);
	}
	syscall_exit_to_user_mode(regs);
	wasm_user_loop(regs);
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
	/*
	 * (the C stack's pointer is 16-byte aligned, as clang assumes for wasm:
	 * it places a frame's arrays with that alignment. pt_regs is not a
	 * multiple of 16 bytes.)
	 */
	p->thread.sp = ALIGN_DOWN((unsigned long)regs, 16);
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
