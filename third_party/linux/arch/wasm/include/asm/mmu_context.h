/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_MMU_CONTEXT_H
#define _ASM_WASM_MMU_CONTEXT_H

#include <linux/mm_types.h>
#include <asm-generic/mm_hooks.h>

/*
 * The user page tables this CPU's engine translates with (x86-64's CR3,
 * AArch64's TTBR0): the engine is told when the task's address space is
 * another (mm/tlb.c).
 */
void wasm_switch_mm(struct mm_struct *next);

static inline void switch_mm(struct mm_struct *prev, struct mm_struct *next,
			     struct task_struct *tsk)
{
	if (prev != next)
		wasm_switch_mm(next);
}
#define switch_mm switch_mm

#include <asm-generic/mmu_context.h>

#endif
