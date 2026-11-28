// SPDX-License-Identifier: GPL-2.0-only
/*
 * The place the kernel shares with the engine, at the end of the guest's
 * memory, after its RAM (kernel/setup.c keeps it out of memblock).
 */
#include <linux/mm.h>
#include <asm/engine.h>

unsigned long wasm_engine_shared_at;
bool wasm_vcpu_made[NR_CPUS];

u8 *wasm_engine_shared(unsigned int cpu)
{
	return __va(wasm_engine_shared_at + (unsigned long)cpu * TM_SHARED_BYTES);
}
