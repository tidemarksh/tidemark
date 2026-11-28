// SPDX-License-Identifier: GPL-2.0-only
/*
 * Tasks. A task's kernel side is a wasm stack (the browser's) and a C stack
 * (in memory: its kernel stack, with its user registers at the top). A switch
 * keeps the C stack pointer and asks the page to suspend this wasm stack and
 * go on with the next task's (JavaScript Promise Integration).
 */
#include <linux/entry-common.h>
#include <linux/irq-entry-common.h>
#include <linux/printk.h>
#include <linux/reboot.h>
#include <linux/sched.h>
#include <linux/sched/debug.h>
#include <linux/sched/task.h>
#include <linux/sched/task_stack.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <asm/switch_to.h>
#include <asm/syscall.h>
#include <asm/wasm.h>

/*
 * Each CPU's tasks that started again on another CPU, whose wasm stacks its
 * worker still holds: let go before this CPU switches to any task (it might
 * be one of them, or a new task with the same task_struct).
 */
#define WASM_DROPS	64
static struct {
	spinlock_t lock;
	unsigned int n;
	struct task_struct *task[WASM_DROPS];
} wasm_drops[NR_CPUS];

static void wasm_drop_later(unsigned int cpu, struct task_struct *p)
{
	unsigned long flags;

	spin_lock_irqsave(&wasm_drops[cpu].lock, flags);
	/* (a full list: that stack stays until a garbage collection) */
	if (wasm_drops[cpu].n < WASM_DROPS)
		wasm_drops[cpu].task[wasm_drops[cpu].n++] = p;
	spin_unlock_irqrestore(&wasm_drops[cpu].lock, flags);
}

static void wasm_drop_stacks(unsigned int cpu)
{
	unsigned int k;

	if (!READ_ONCE(wasm_drops[cpu].n))
		return;
	spin_lock(&wasm_drops[cpu].lock);
	for (k = 0; k < wasm_drops[cpu].n; k++)
		wasm_host_drop_stack(wasm_drops[cpu].task[k]);
	wasm_drops[cpu].n = 0;
	spin_unlock(&wasm_drops[cpu].lock);
}

/* a restored machine: no CPU holds a stack */
void wasm_drops_forget(void)
{
	unsigned int cpu;

	for (cpu = 0; cpu < NR_CPUS; cpu++)
		wasm_drops[cpu].n = 0;
}

static int __init wasm_drops_init(void)
{
	unsigned int cpu;

	for (cpu = 0; cpu < NR_CPUS; cpu++)
		spin_lock_init(&wasm_drops[cpu].lock);
	return 0;
}
early_initcall(wasm_drops_init);

/*
 * A kernel thread about to wait where it may start again elsewhere
 * (kernel/kthread.c): it is let go of this CPU while it waits, and held again
 * if it is woken here (wasm_restart_cancel); woken on another CPU, it starts
 * there in fn(arg) on a fresh stack.
 */
void wasm_restart_point(void (*fn)(void *), void *arg)
{
	current->thread.restart_fn = fn;
	current->thread.restart_arg = arg;
	/* (and moved now, if its affinity changed to exclude this CPU) */
	sched_stay_release();
}

void wasm_restart_cancel(void)
{
	migrate_disable();
	current->thread.restart_fn = NULL;
}

bool wasm_kthread_move(void (*fn)(void *), void *arg)
{
	/* (its own mask: while it is held, cpus_ptr is this CPU's) */
	if (cpumask_test_cpu(smp_processor_id(), &current->cpus_mask))
		return false;
	/* (let go here; the stopper moves it, and it starts again in fn(arg) there) */
	wasm_restart_point(fn, arg);
	BUG();
}

/* a user task that started again on another CPU: the rest of its way to user mode, from its pt_regs */
void wasm_user_restart(void *regs)
{
	local_irq_disable();
	irqentry_exit_to_user_mode(regs);
	wasm_user_loop(regs);
}

void wasm_exit_to_user_schedule(struct pt_regs *regs)
{
	wasm_restart_point(wasm_user_restart, regs);
	schedule();
	wasm_restart_cancel();
}

struct task_struct *__switch_to(struct task_struct *prev,
				struct task_struct *next)
{
	unsigned int cpu = smp_processor_id();
	struct task_struct *last;
	bool dead = READ_ONCE(prev->__state) == TASK_DEAD;

	wasm_drop_stacks(cpu);
	/* (what the instruction set's processor has of prev goes to prev: its FPU) */
	wasm_isa_switch_out(prev);
	if (next->thread.stack_cpu >= 0 && next->thread.stack_cpu != cpu) {
		/* its stack is another CPU's: only a task at a restart point comes here */
		BUG_ON(!next->thread.restart_fn);
		wasm_drop_later(next->thread.stack_cpu, next);
		next->thread.stack_cpu = -1;
		next->thread.sp = ALIGN_DOWN((unsigned long)task_pt_regs(next), 16);
	}
	if (dead)
		prev->thread.stack_cpu = -1;
	prev->thread.sp = wasm_get_stack_pointer();
	last = wasm_host_switch_task(prev, next, dead);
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
	void (*restart)(void *) = current->thread.restart_fn;

	/* this worker holds its stack now: the task stays on this CPU */
	current->thread.stack_cpu = smp_processor_id();
	if (restart)
		schedule_tail_restarted(last);
	else
		schedule_tail(last);
	migrate_disable();
	if (restart) {
		/* (started again here from a restart point: it does not return) */
		current->thread.restart_fn = NULL;
		current->thread.parked = false;
		restart(current->thread.restart_arg);
		BUG();
	}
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
	/*
	 * (no stack yet: it starts on the CPU that first runs it; the parent's
	 * hold on its CPU, which fork copied with the CPUs it may run on then,
	 * is not the child's)
	 */
	p->thread.stack_cpu = -1;
	p->thread.restart_fn = NULL;
	p->thread.parked = false;
	p->migration_disabled = 0;
	p->cpus_ptr = &p->cpus_mask;
	p->nr_cpus_allowed = cpumask_weight(&p->cpus_mask);
	if (args->fn)
		*regs = (struct pt_regs) WASM_KERNEL_REGS;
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

/* the machine can power off (reboot(2) halts instead when nothing says so) */
static void wasm_power_off(void)
{
	machine_power_off();
}

static int __init wasm_power_off_init(void)
{
	register_platform_power_off(wasm_power_off);
	return 0;
}
device_initcall(wasm_power_off_init);
