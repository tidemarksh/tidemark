/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_IRQ_H
#define _ASM_WASM_IRQ_H

#define NR_IRQS	64

/* the numbers a device's message may carry (kernel/msi.c) */
#define WASM_MSI_VECTORS	256

/* an interrupt's number is the device tree's (no legacy ISA numbers to remap) */
#define irq_canonicalize(irq)	(irq)

#ifndef __ASSEMBLY__

#include <linux/types.h>
#include <asm/cache.h>

/*
 * What one CPU shares with the page: the interrupts that wait for it (a bit
 * each), and when its timer is due. The page's watcher sets a CPU's timer
 * bit when its deadline comes, and wakes the CPU if it waits.
 */
struct wasm_cpu_area {
	u32 pending;
	/*
	 * the page's Pause (WASM_IRQ_PAUSE): 1 asked, 2 this CPU holds (the
	 * kernel's), 0 it goes on (the page's)
	 */
	u32 paused;
	/* nanoseconds of the page's clock; U64_MAX: none */
	u64 deadline;
	/* the devices' messages (MSI-X) that wait: a bit for each number (kernel/msi.c) */
	u64 msi[WASM_MSI_VECTORS / 64];
} __aligned(L1_CACHE_BYTES);

#define WASM_IRQ_TIMER	(1U << 0)
/* one of msi[] is set */
#define WASM_IRQ_MSI	(1U << 1)
/* from other CPUs (kernel/smp.c) */
#define WASM_IRQ_RESCHEDULE	(1U << 2)
#define WASM_IRQ_CALL_FUNC	(1U << 3)
#define WASM_IRQ_IRQ_WORK	(1U << 4)
#define WASM_IRQ_STOP		(1U << 5)
#define WASM_IRQ_IPI		(WASM_IRQ_RESCHEDULE | WASM_IRQ_CALL_FUNC | \
				 WASM_IRQ_IRQ_WORK | WASM_IRQ_STOP)
/* from the page, to CPU 0: the power button (ACPI's), Ctrl+Alt+Del */
#define WASM_IRQ_POWER		(1U << 6)
#define WASM_IRQ_CTRL_ALT_DEL	(1U << 7)
/* save the machine (Suspend: kernel/park.c) */
#define WASM_IRQ_SUSPEND	(1U << 8)
/* the page's: hold this CPU where it is until the page lets it go (its Pause) */
#define WASM_IRQ_PAUSE		(1U << 9)

extern struct wasm_cpu_area wasm_cpu_areas[];
/* what the watcher waits on: the kernel adds 1 when a deadline changes */
extern u32 wasm_timer_changed;

void wasm_do_interrupts(void);
/* a device's message `hwirq` came (kernel/msi.c) */
void wasm_msi_interrupt(unsigned int hwirq);
/* interrupts from other CPUs came (kernel/smp.c) */
void wasm_ipi_interrupt(u32 pending);
/* the timer's interrupt (kernel/time.c) */
void wasm_timer_interrupt(void);
struct pt_regs;
void wasm_take_interrupts(struct pt_regs *regs);

#endif /* !__ASSEMBLY__ */

#endif
