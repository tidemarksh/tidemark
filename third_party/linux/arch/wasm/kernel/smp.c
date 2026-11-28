// SPDX-License-Identifier: GPL-2.0-only
/*
 * Several CPUs. Each is a worker of the page with its own instance of the
 * kernel on the one shared memory (and its own processor of the engine for
 * the programs); a CPU's number, current, its C stack and its interrupt flag
 * are the instance's wasm globals. CPU 0 asks the page to start each other
 * one (wasm_host_start_cpu), which enters the kernel at
 * wasm_secondary_start (kernel/cpu.S) on the CPU's idle task.
 *
 * An interrupt between CPUs is a bit in the target's area (asm/irq.h): the
 * sender sets it, wakes the CPU if it waits for one and stops its program if
 * one runs (the engine's kick); the target takes it as every interrupt
 * (kernel/irq.c).
 */
#include <linux/completion.h>
#include <linux/cpu.h>
#include <linux/delay.h>
#include <linux/interrupt.h>
#include <linux/irq_work.h>
#include <linux/of.h>
#include <linux/sched.h>
#include <linux/sched/hotplug.h>
#include <linux/sched/mm.h>
#include <linux/smp.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/wasm.h>

void wasm_clockevent_init(unsigned int cpu);

static DECLARE_COMPLETION(wasm_cpu_running);

void __init wasm_smp_init_cpus(void)
{
	struct device_node *cpus = of_find_node_by_path("/cpus"), *dn;
	unsigned int n = 0;

	for_each_child_of_node(cpus, dn) {
		if (!of_node_is_type(dn, "cpu"))
			continue;
		if (n < nr_cpu_ids)
			set_cpu_possible(n, true);
		n++;
	}
	of_node_put(cpus);
	if (!n)
		set_cpu_possible(0, true);
}

void __init smp_prepare_boot_cpu(void)
{
}

void __init smp_prepare_cpus(unsigned int max_cpus)
{
	unsigned int cpu;

	for_each_possible_cpu(cpu)
		if (cpu < max_cpus)
			set_cpu_present(cpu, true);
}

int __cpu_up(unsigned int cpu, struct task_struct *idle)
{
	/* (its stack will be that CPU's: it starts there) */
	idle->thread.stack_cpu = cpu;
	wasm_host_start_cpu(cpu, idle);
	wait_for_completion_timeout(&wasm_cpu_running, msecs_to_jiffies(30000));
	if (!cpu_online(cpu)) {
		pr_crit("CPU%u: did not come online\n", cpu);
		return -EIO;
	}
	return 0;
}

void wasm_secondary_entry(void)
{
	unsigned int cpu = smp_processor_id();
	struct mm_struct *mm = &init_mm;

	mmgrab(mm);
	current->active_mm = mm;
	notify_cpu_starting(cpu);
	wasm_clockevent_init(cpu);
	set_cpu_online(cpu, true);
	complete(&wasm_cpu_running);
	local_irq_enable();
	cpu_startup_entry(CPUHP_AP_ONLINE_IDLE);
}

void __init smp_cpus_done(unsigned int max_cpus)
{
	pr_info("SMP: %u CPUs online\n", num_online_cpus());
}

/* an interrupt to `cpu`: its bit, the CPU woken, its program stopped */
static void wasm_send_ipi(int cpu, u32 bit)
{
	struct wasm_cpu_area *a = &wasm_cpu_areas[cpu];

	__atomic_fetch_or(&a->pending, bit, __ATOMIC_SEQ_CST);
	__builtin_wasm_memory_atomic_notify((int *)&a->pending, 1);
	if (READ_ONCE(wasm_vcpu_made[cpu]))
		tm_vcpu_kick(cpu, 1);
}

void arch_smp_send_reschedule(int cpu)
{
	wasm_send_ipi(cpu, WASM_IRQ_RESCHEDULE);
}

void arch_send_call_function_single_ipi(int cpu)
{
	wasm_send_ipi(cpu, WASM_IRQ_CALL_FUNC);
}

void arch_send_call_function_ipi_mask(const struct cpumask *mask)
{
	int cpu;

	for_each_cpu(cpu, mask)
		wasm_send_ipi(cpu, WASM_IRQ_CALL_FUNC);
}

void arch_irq_work_raise(void)
{
	wasm_send_ipi(smp_processor_id(), WASM_IRQ_IRQ_WORK);
}

void smp_send_stop(void)
{
	int cpu;

	for_each_online_cpu(cpu)
		if (cpu != smp_processor_id())
			wasm_send_ipi(cpu, WASM_IRQ_STOP);
}

/* the interrupts between CPUs that came (kernel/irq.c) */
void wasm_ipi_interrupt(u32 pending)
{
	if (pending & WASM_IRQ_RESCHEDULE)
		scheduler_ipi();
	if (pending & WASM_IRQ_CALL_FUNC)
		generic_smp_call_function_interrupt();
	if (pending & WASM_IRQ_IRQ_WORK)
		irq_work_run();
	if (pending & WASM_IRQ_STOP) {
		/* (a word nothing writes or wakes: the CPU waits for good) */
		static int never;

		set_cpu_online(smp_processor_id(), false);
		for (;;)
			__builtin_wasm_memory_atomic_wait32(&never, 0, -1);
	}
}
