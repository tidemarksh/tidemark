/* SPDX-License-Identifier: GPL-2.0-only */
/* Several CPUs (kernel/smp.c): each one's number is its instance's wasm global. */
#ifndef _ASM_WASM_SMP_H
#define _ASM_WASM_SMP_H

#include <linux/cpumask.h>

unsigned int wasm_get_cpu(void);
#define raw_smp_processor_id()	((int)wasm_get_cpu())

void arch_send_call_function_single_ipi(int cpu);
void arch_send_call_function_ipi_mask(const struct cpumask *mask);

/* the CPUs the device tree lists (setup_arch) */
void __init wasm_smp_init_cpus(void);
/* a CPU's start, in its new instance (kernel/cpu.S) */
void wasm_secondary_entry(void);

#endif
