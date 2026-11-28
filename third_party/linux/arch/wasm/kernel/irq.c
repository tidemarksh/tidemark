// SPDX-License-Identifier: GPL-2.0-only
/*
 * Interrupts on or off: a flag of the CPU (a wasm global). Nothing interrupts
 * wasm code: an interrupt waits until the kernel looks for it.
 */
#include <linux/init.h>
#include <linux/irq.h>
#include <linux/irqflags.h>
#include <asm/wasm.h>

unsigned long arch_local_save_flags(void)
{
	return wasm_get_irq_flags();
}

void arch_local_irq_restore(unsigned long flags)
{
	wasm_set_irq_flags(flags);
}

/* the interrupts of the CPUs and devices: none yet (a timer comes with the scheduler's) */
void __init init_IRQ(void)
{
}
