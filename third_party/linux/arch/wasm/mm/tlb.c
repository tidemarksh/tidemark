// SPDX-License-Identifier: GPL-2.0-only
/*
 * The translations of user addresses this CPU's processor keeps (the engine's
 * TLB), dropped when the kernel changes the page tables, as a guest's own
 * invalidation would (x86's INVLPG, AArch64's TLBI). Only this CPU's: another
 * CPU's comes with more than one CPU. A CPU whose processor does not exist
 * yet keeps none.
 */
#include <linux/mm.h>
#include <asm/engine.h>
#include <asm/mmu_context.h>
#include <asm/tlbflush.h>
#include <asm/wasm.h>

/* more pages than this are dropped with the whole address space's */
#define WASM_FLUSH_PAGES	32

static void wasm_flush(u32 kind, unsigned long addr)
{
	if (wasm_vcpu_made[wasm_get_cpu()])
		tm_vcpu_flush(kind, addr);
}

void flush_tlb_all(void)
{
	wasm_flush(TM_FLUSH_ALL, 0);
}

void flush_tlb_mm(struct mm_struct *mm)
{
	wasm_flush(TM_FLUSH_NONGLOBAL, 0);
}

void flush_tlb_page(struct vm_area_struct *vma, unsigned long addr)
{
	wasm_flush(TM_FLUSH_PAGE, addr);
}

void flush_tlb_range(struct vm_area_struct *vma, unsigned long start,
		     unsigned long end)
{
	unsigned long a;

	if ((end - start) >> PAGE_SHIFT > WASM_FLUSH_PAGES) {
		wasm_flush(TM_FLUSH_NONGLOBAL, 0);
		return;
	}
	for (a = start & PAGE_MASK; a < end; a += PAGE_SIZE)
		wasm_flush(TM_FLUSH_PAGE, a);
}

/* the processor's page tables are the task's own at each entry to user mode (its CR3 or TTBR0 in its state) */
void wasm_switch_mm(struct mm_struct *next)
{
}
