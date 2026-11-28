/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The translations of user addresses this CPU's engine keeps: dropped when the
 * kernel changes the page tables (mm/tlb.c tells the engine). The kernel's
 * own addresses are not translated, so there is nothing to flush for them.
 */
#ifndef _ASM_WASM_TLBFLUSH_H
#define _ASM_WASM_TLBFLUSH_H

#include <linux/mm_types.h>

void flush_tlb_all(void);
void flush_tlb_mm(struct mm_struct *mm);
void flush_tlb_page(struct vm_area_struct *vma, unsigned long addr);
void flush_tlb_range(struct vm_area_struct *vma, unsigned long start,
		     unsigned long end);

static inline void flush_tlb_kernel_range(unsigned long start,
					  unsigned long end)
{
}

#endif
