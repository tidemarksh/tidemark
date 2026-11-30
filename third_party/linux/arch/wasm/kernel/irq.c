// SPDX-License-Identifier: GPL-2.0-only
/*
 * Interrupts. Nothing interrupts wasm code: an interrupt is a bit in the CPU's
 * area (asm/irq.h), which the kernel looks at when it turns interrupts on and
 * when it waits (the idle loop). The page's watcher sets the timer's bit.
 */
#include <linux/cpumask.h>
#include <linux/entry-common.h>
#include <linux/hardirq.h>
#include <linux/init.h>
#include <linux/irq.h>
#include <linux/irqchip.h>
#include <linux/irqflags.h>
#include <linux/reboot.h>
#include <linux/sched.h>
#include <linux/smp.h>
#include <asm/engine.h>
#include <asm/irq_regs.h>
#include <asm/wasm.h>

void wasm_park_request(void);

struct wasm_cpu_area wasm_cpu_areas[NR_CPUS] = {
	[0 ... NR_CPUS - 1] = { .deadline = U64_MAX },
};
u32 wasm_timer_changed;

static inline struct wasm_cpu_area *this_area(void)
{
	return &wasm_cpu_areas[wasm_get_cpu()];
}

/* the registers of an interrupt taken in the kernel: not user mode (asm/user-regs.h) */
static struct pt_regs wasm_kernel_regs[NR_CPUS] = {
	[0 ... NR_CPUS - 1] = WASM_KERNEL_REGS,
};

/*
 * The page's Pause: this CPU holds where it is, in its interrupt, until the
 * page lets it go. It says it holds (2), which the page waits for from every
 * CPU before it stops the clock: the guest sees no time pass while all hold.
 */
static void wasm_pause(void)
{
	u32 *paused = &this_area()->paused;

	if (__atomic_load_n(paused, __ATOMIC_SEQ_CST) != 1)
		return;
	__atomic_store_n(paused, 2, __ATOMIC_SEQ_CST);
	__builtin_wasm_memory_atomic_notify((int *)paused, -1);
	while (__atomic_load_n(paused, __ATOMIC_SEQ_CST) == 2)
		__builtin_wasm_memory_atomic_wait32((int *)paused, 2, -1);
}

/*
 * Take the interrupts that wait, as an architecture's interrupt entry does
 * (x86's system vectors): the generic entry and exit (RCU's view of an idle
 * CPU, the deferred rearming of the timer: linux/irq-entry-common.h), and
 * the handlers in hard interrupt context between them. Called where
 * interrupts were on, so the registers say they were (asm/ptrace.h).
 */
void wasm_do_interrupts(void)
{
	wasm_set_irq_flags(ARCH_IRQ_DISABLED);
	wasm_take_interrupts(&wasm_kernel_regs[wasm_get_cpu()]);
	wasm_set_irq_flags(ARCH_IRQ_ENABLED);
}

/*
 * The same with the registers they came in on (with interrupts off): the
 * kernel's empty ones, or a user program's, whose exit to user mode then
 * delivers signals and schedules, and leaves interrupts off.
 */
void wasm_take_interrupts(struct pt_regs *regs)
{
	struct pt_regs *old;
	irqentry_state_t state;
	u32 pending;

	state = irqentry_enter(regs);
	old = set_irq_regs(regs);
	irq_enter_rcu();
	pending = __atomic_exchange_n(&this_area()->pending, 0, __ATOMIC_SEQ_CST);
	if (pending & WASM_IRQ_TIMER)
		wasm_timer_interrupt();
	if (pending & WASM_IRQ_IPI)
		wasm_ipi_interrupt(pending);
	/* (as a machine's power button and keyboard: an orderly power off, init's Ctrl+Alt+Del) */
	if (pending & WASM_IRQ_POWER)
		orderly_poweroff(true);
	if (pending & WASM_IRQ_CTRL_ALT_DEL)
		ctrl_alt_del();
	if (pending & WASM_IRQ_SUSPEND)
		wasm_park_request();
	if (pending & WASM_IRQ_PAUSE)
		wasm_pause();
	if (pending & WASM_IRQ_MSI) {
		int w;

		for (w = 0; w < WASM_MSI_VECTORS / 64; w++) {
			u64 bits = __atomic_exchange_n(&this_area()->msi[w], 0,
						       __ATOMIC_SEQ_CST);

			while (bits) {
				unsigned int b = __builtin_ctzll(bits);

				bits &= bits - 1;
				wasm_msi_interrupt(w * 64 + b);
			}
		}
	}
	irq_exit_rcu();
	set_irq_regs(old);
	irqentry_exit(regs, state);
}

unsigned long arch_local_save_flags(void)
{
	return wasm_get_irq_flags();
}

void arch_local_irq_restore(unsigned long flags)
{
	wasm_set_irq_flags(flags);
	if (flags == ARCH_IRQ_ENABLED &&
	    __atomic_load_n(&this_area()->pending, __ATOMIC_RELAXED))
		wasm_do_interrupts();
}

/* the engine's look at this CPU's translations while it is idle (arch_cpu_idle) */
static void wasm_idle_look(void)
{
	if (READ_ONCE(wasm_vcpu_made[smp_processor_id()]) && tm_vcpu_idle())
		wasm_host_take_sent();
}

/*
 * Wait for an interrupt (called with interrupts off; returns with them on):
 * look for a while, then sleep on the area until the watcher wakes the CPU.
 */
void arch_cpu_idle(void)
{
	u32 *pending = &this_area()->pending;
	int i;

	for (i = 0; i < 2000; i++) {
		if (__atomic_load_n(pending, __ATOMIC_ACQUIRE))
			break;
		cpu_relax();
	}
	/*
	 * (on each idle, and every few seconds of a long one, the engine looks at
	 * what this CPU's programs ran: translations unused for a while are let
	 * go even when no program runs to give it a turn; it looks at most once
	 * a second)
	 */
	wasm_idle_look();
	while (!__atomic_load_n(pending, __ATOMIC_ACQUIRE)) {
		if (__builtin_wasm_memory_atomic_wait32((int *)pending, 0,
							5000000000LL) == 2)
			wasm_idle_look();
	}
	raw_local_irq_enable();
}

/* this CPU's interrupts that came, taken with interrupts kept off (a CPU held in its idle loop: kernel/park.c) */
void wasm_take_pending(void)
{
	if (__atomic_load_n(&this_area()->pending, __ATOMIC_RELAXED))
		wasm_take_interrupts(&wasm_kernel_regs[wasm_get_cpu()]);
}

/* the devices' interrupt controller, from the device tree (kernel/msi.c) */
void __init init_IRQ(void)
{
	irqchip_init();
}

/*
 * A CPU that spins (on a lock, for another CPU's answer) with interrupts on
 * takes them, as a processor would: the CPU it waits for may wait for this
 * one's answer to an interrupt.
 */
void wasm_cpu_relax(void)
{
	/*
	 * (the page's Pause holds a CPU that spins too, with interrupts off:
	 * it may wait for one that holds)
	 */
	if (unlikely(__atomic_load_n(&this_area()->paused, __ATOMIC_RELAXED) == 1))
		wasm_pause();
	if (wasm_get_irq_flags() == ARCH_IRQ_ENABLED &&
	    __atomic_load_n(&this_area()->pending, __ATOMIC_RELAXED))
		wasm_do_interrupts();
}
