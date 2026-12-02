// SPDX-License-Identifier: GPL-2.0-only
/*
 * Saving the machine (Suspend). A task's kernel side is a wasm stack, which
 * cannot be saved: the machine is saved when every task waits where its state
 * is all in memory, and when it is restored, every task starts again on a
 * fresh stack from there. Those places are
 * the restart points (asm/processor.h: a kernel thread's waits that hold
 * nothing, the reschedule on the way to user mode) and the park points (the
 * kernel threads' loops, patch 0011; a user task on its way to user mode,
 * its signals and its system call's restart done: wasm_park_user).
 *
 * The page asks on CPU 0 (WASM_IRQ_SUSPEND); wasm_parkd asks every task to
 * park (a user task with TIF_NOTIFY_SIGNAL, which ends its interruptible
 * waits and restarts its system call; a kernel thread is woken in its
 * interruptible or idle wait, which ends at its park point), for at most
 * WASM_PARK_TIMEOUT_MS, then parks itself. CPU 0's idle loop, with every
 * other CPU held in theirs, finds every task parked and asks the page to
 * save the machine (wasm_host_snapshot): the memory, the devices, the
 * clock. A task an interrupt wakes meanwhile runs to its park point first (a
 * held CPU lets it run); once the other CPUs are frozen, CPU 0 looks again; a
 * machine whose tasks keep waking, or whose CPUs do not stop, for
 * WASM_PARK_TIMEOUT_MS is not saved. A restored machine enters
 * wasm_resume_start (kernel/cpu.S) on CPU 0's idle task: every task's stack
 * is gone; the other CPUs start again in their idle loops, and the parked
 * tasks are woken.
 */
#include <linux/atomic.h>
#include <linux/cpu.h>
#include <linux/kthread.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/smp.h>
#include <linux/timekeeping.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/wasm.h>

/*
 * How long tasks may take to park, and the CPUs to stop: as long as the
 * freezer gives tasks to freeze (kernel/power/process.c,
 * freeze_timeout_msecs). Most park within a second; one in an uninterruptible
 * wait (its I/O, a sleep) parks when that ends.
 */
#define WASM_PARK_TIMEOUT_MS (20 * MSEC_PER_SEC)

/* tasks are asked to park */
static bool wasm_parking;
/* everything but the idle tasks is parked: CPU 0's idle loop saves the machine */
static bool wasm_park_final;
/*
 * The other CPUs held in their idle loops (taking their interrupts), and
 * those of them that stopped taking them while the memory is copied
 * (wasm_saving: nothing may change it then)
 */
static atomic_t wasm_held = ATOMIC_INIT(0);
static atomic_t wasm_frozen = ATOMIC_INIT(0);
static u32 wasm_saving;
/* the page asked (from CPU 0's interrupt) */
static bool wasm_park_asked;
/* when the last step gives up (the page's clock, ns) */
static u64 wasm_final_until;
static struct task_struct *wasm_parkd_task;

void wasm_user_restart(void *regs);
void wasm_take_pending(void);
void wasm_drops_forget(void);
void wasm_isa_forget_cpus(void);

bool wasm_park_pending(void)
{
	return READ_ONCE(wasm_parking);
}

void wasm_park_point(void (*fn)(void *), void *arg)
{
	if (!READ_ONCE(wasm_parking))
		return;
	current->thread.parked = true;
	for (;;) {
		set_current_state(TASK_IDLE);
		if (!READ_ONCE(wasm_parking))
			break;
		wasm_restart_point(fn, arg);
		schedule();
		wasm_restart_cancel();
	}
	__set_current_state(TASK_RUNNING);
	current->thread.parked = false;
}

/* a user task on its way to user mode, its signals done (the instruction set's arch_do_signal_or_restart) */
void wasm_park_user(struct pt_regs *regs)
{
	wasm_park_point(wasm_user_restart, regs);
}

/* waits where its state is all in memory, or has none to save */
static bool wasm_task_parked(struct task_struct *t)
{
	if (t->exit_state || is_idle_task(t))
		return true;
	if (READ_ONCE(t->on_cpu))
		return false;
	/* (never run, or started again elsewhere: it starts on a fresh stack anyway) */
	if (READ_ONCE(t->thread.stack_cpu) < 0)
		return true;
	return READ_ONCE(t->thread.restart_fn) &&
	       READ_ONCE(t->__state) != TASK_RUNNING;
}

static void wasm_unpark_all(void)
{
	struct task_struct *g, *t;

	WRITE_ONCE(wasm_park_final, false);
	WRITE_ONCE(wasm_parking, false);
	rcu_read_lock();
	for_each_process_thread(g, t)
		if (READ_ONCE(t->thread.parked))
			wake_up_state(t, TASK_IDLE);
	rcu_read_unlock();
}

/* the first task that has not parked (NULL: none), and every one asked again */
static struct task_struct *wasm_ask_to_park(void)
{
	struct task_struct *g, *t, *blocker = NULL;

	for_each_process_thread(g, t) {
		unsigned int state;

		if (t == current || wasm_task_parked(t))
			continue;
		if (!blocker)
			blocker = t;
		if (!(t->flags & PF_KTHREAD)) {
			set_notify_signal(t);
			continue;
		}
		state = READ_ONCE(t->__state);
		if (state & TASK_INTERRUPTIBLE)
			wake_up_state(t, TASK_INTERRUPTIBLE);
		else if ((state & TASK_IDLE) == TASK_IDLE)
			wake_up_state(t, TASK_IDLE);
	}
	return blocker;
}

/* wasm_parkd started again on a restored machine (its park point) */
static void wasm_parkd_restart(void *unused);

static void wasm_park_cycle(void)
{
	unsigned long until = jiffies + msecs_to_jiffies(WASM_PARK_TIMEOUT_MS);
	char comm[TASK_COMM_LEN] = "";
	pid_t pid = 0;

	WRITE_ONCE(wasm_parking, true);
	for (;;) {
		struct task_struct *blocker;

		rcu_read_lock();
		blocker = wasm_ask_to_park();
		if (blocker) {
			get_task_comm(comm, blocker);
			pid = task_pid_nr(blocker);
		}
		rcu_read_unlock();
		if (!blocker)
			break;
		if (time_after(jiffies, until)) {
			pr_warn("wasm: the machine was not saved: %s[%d] did not stop\n",
				comm, pid);
			wasm_unpark_all();
			wasm_host_saved(-EBUSY);
			return;
		}
		schedule_timeout_idle(msecs_to_jiffies(10));
	}
	/* this one too: CPU 0's idle loop saves the machine */
	WRITE_ONCE(wasm_final_until,
		   wasm_host_time_ns() + WASM_PARK_TIMEOUT_MS * NSEC_PER_MSEC);
	WRITE_ONCE(wasm_park_final, true);
	wasm_park_point(wasm_parkd_restart, NULL);
}

static int wasm_parkd(void *unused)
{
	for (;;) {
		set_current_state(TASK_IDLE);
		if (!READ_ONCE(wasm_park_asked)) {
			wasm_restart_point(wasm_parkd_restart, NULL);
			schedule();
			wasm_restart_cancel();
		}
		__set_current_state(TASK_RUNNING);
		if (xchg(&wasm_park_asked, false))
			wasm_park_cycle();
	}
	return 0;
}

static void wasm_parkd_restart(void *unused)
{
	kthread_exit(wasm_parkd(NULL));
}

static int __init wasm_parkd_init(void)
{
	wasm_parkd_task = kthread_run(wasm_parkd, NULL, "wasm_parkd");
	return PTR_ERR_OR_ZERO(wasm_parkd_task);
}
early_initcall(wasm_parkd_init);

/* the page asked to save the machine (CPU 0's interrupt) */
void wasm_park_request(void)
{
	WRITE_ONCE(wasm_park_asked, true);
	if (wasm_parkd_task)
		wake_up_process(wasm_parkd_task);
}

/* the first task that is not parked (NULL: none) */
static struct task_struct *wasm_unparked(void)
{
	struct task_struct *g, *t;

	for_each_process_thread(g, t)
		if (!wasm_task_parked(t))
			return t;
	return NULL;
}

/* the other CPUs take interrupts again */
static void wasm_thaw(void)
{
	__atomic_store_n(&wasm_saving, 0, __ATOMIC_SEQ_CST);
	__builtin_wasm_memory_atomic_notify((int *)&wasm_saving, -1);
}

/*
 * CPU 0, every task parked: every other CPU held, then frozen, then the page
 * saves the machine. A task that woke meanwhile runs to its park point first:
 * on another CPU, which stops holding to run it; on this one, which returns to
 * its idle loop to run it (and comes back here).
 */
static void wasm_save_machine(void)
{
	char comm[TASK_COMM_LEN] = "";
	struct task_struct *t;
	int r;

	for (;;) {
		bool frozen = false;

		if (atomic_read(&wasm_held) == (int)num_online_cpus() - 1) {
			rcu_read_lock();
			t = wasm_unparked();
			rcu_read_unlock();
			if (!t) {
				/* the other CPUs take no interrupts while the memory is copied */
				__atomic_store_n(&wasm_saving, 1, __ATOMIC_SEQ_CST);
				while (!frozen && atomic_read(&wasm_held) ==
						      (int)num_online_cpus() - 1)
					frozen = atomic_read(&wasm_frozen) ==
						 (int)num_online_cpus() - 1;
				/* (frozen, nothing changes: a task that woke before is seen now) */
				if (frozen) {
					rcu_read_lock();
					t = wasm_unparked();
					rcu_read_unlock();
				}
				if (frozen && !t) {
					r = wasm_host_snapshot();
					if (r)
						pr_warn("wasm: the machine was not saved (%d)\n", r);
					wasm_thaw();
					break;
				}
				wasm_thaw();
			}
		}
		if (wasm_host_time_ns() > READ_ONCE(wasm_final_until)) {
			rcu_read_lock();
			t = wasm_unparked();
			if (t)
				get_task_comm(comm, t);
			rcu_read_unlock();
			pr_warn("wasm: the machine was not saved: %s\n",
				t ? comm : "a CPU did not stop");
			r = -EBUSY;
			break;
		}
		if (need_resched())
			return;
		wasm_take_pending();
		cpu_relax();
	}
	wasm_unpark_all();
	wasm_host_saved(r);
}

/* another CPU, in its idle loop: held there while CPU 0 saves the machine (it takes its interrupts) */
static void wasm_hold(void)
{
	u32 *pending = &wasm_cpu_areas[smp_processor_id()].pending;

	atomic_inc(&wasm_held);
	while (READ_ONCE(wasm_park_final)) {
		if (__atomic_load_n(&wasm_saving, __ATOMIC_SEQ_CST)) {
			/* (the memory is being copied: nothing is touched until it is) */
			atomic_inc(&wasm_frozen);
			while (__atomic_load_n(&wasm_saving, __ATOMIC_SEQ_CST))
				__builtin_wasm_memory_atomic_wait32((int *)&wasm_saving, 1, 1000000);
			atomic_dec(&wasm_frozen);
			continue;
		}
		wasm_take_pending();
		/* (a task woke here: it runs to its park point first) */
		if (need_resched())
			break;
		__builtin_wasm_memory_atomic_wait32((int *)pending, 0, 1000000);
	}
	atomic_dec(&wasm_held);
}

/* the idle loop's top, interrupts off: where a CPU is when the machine is saved (and starts again when restored) */
void arch_cpu_idle_enter(void)
{
	if (!READ_ONCE(wasm_park_final))
		return;
	if (smp_processor_id() == 0)
		wasm_save_machine();
	else
		wasm_hold();
}

/*
 * The wall clock is the page's again (its clock went on from the saved time,
 * so CLOCK_REALTIME was behind by the time the machine was stopped), as a
 * machine's clock is set from its RTC when it resumes.
 */
static void wasm_wall_clock_on(void)
{
	struct timespec64 host = ns_to_timespec64(wasm_host_wall_ns());

	do_settimeofday64(&host);
}

/* a restored machine: CPU 0 on its idle task, every task's stack gone (kernel/cpu.S) */
void wasm_resume_entry(void)
{
	struct task_struct *g, *t;
	unsigned int cpu;

	wasm_isa_forget_cpus();
	wasm_drops_forget();
	for (cpu = 0; cpu < NR_CPUS; cpu++)
		wasm_vcpu_made[cpu] = false;
	for_each_process_thread(g, t)
		t->thread.stack_cpu = -1;
	for_each_possible_cpu(cpu)
		idle_task(cpu)->thread.stack_cpu = cpu;
	WRITE_ONCE(wasm_park_final, false);
	atomic_set(&wasm_held, 0);
	atomic_set(&wasm_frozen, 0);
	wasm_saving = 0;
	/*
	 * Each CPU takes its timer's interrupt first, which programs its next
	 * event again: one that came while the memory was copied is not lost.
	 */
	for_each_online_cpu(cpu)
		__atomic_fetch_or(&wasm_cpu_areas[cpu].pending, WASM_IRQ_TIMER,
				  __ATOMIC_SEQ_CST);
	for_each_online_cpu(cpu)
		if (cpu != 0)
			wasm_host_resume_cpu(cpu, idle_task(cpu));
	wasm_unpark_all();
	wasm_wall_clock_on();
	pr_info("wasm: the machine was restored\n");
	local_irq_enable();
	cpu_startup_entry(CPUHP_ONLINE);
}

/* another CPU of a restored machine, on its idle task */
void wasm_secondary_resumed(void)
{
	local_irq_enable();
	cpu_startup_entry(CPUHP_ONLINE);
}
