// SPDX-License-Identifier: GPL-2.0-only
/*
 * The translations of user addresses the engine keeps. Until the engine runs
 * user programs (it is not linked in yet), there are none to drop.
 */
#include <linux/mm.h>
#include <asm/mmu_context.h>
#include <asm/tlbflush.h>

void flush_tlb_all(void)
{
}

void flush_tlb_mm(struct mm_struct *mm)
{
}

void flush_tlb_page(struct vm_area_struct *vma, unsigned long addr)
{
}

void flush_tlb_range(struct vm_area_struct *vma, unsigned long start,
		     unsigned long end)
{
}

void wasm_switch_mm(struct mm_struct *next)
{
}
