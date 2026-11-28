// SPDX-License-Identifier: GPL-2.0-only
/*
 * The translations of user addresses the CPUs' processors keep (the engine's
 * TLBs), dropped when the kernel changes the page tables, as a guest's own
 * invalidation would (x86's INVLPG, AArch64's TLBI). A CPU's processor keeps
 * those of the address space it ran last (the instruction set's
 * kernel/engine.c); an address space's mm_cpumask names the CPUs that may
 * keep some (set when one enters it, never cleared: a CPU that moved on
 * finds it has none). The others are asked with a call between CPUs, as x86
 * does; a CPU whose processor does not exist yet keeps none.
 */
#include <linux/mm.h>
#include <linux/smp.h>
#include <asm/engine.h>
#include <asm/mmu_context.h>
#include <asm/tlbflush.h>
#include <asm/wasm.h>

/* more pages than this are dropped with the whole address space's */
#define WASM_FLUSH_PAGES	32

struct wasm_flush {
	struct mm_struct *mm;	/* NULL: every address space */
	unsigned long start, end;	/* end 0: all of it */
};

/* this CPU's processor runs with the page tables at cr3 last (the instruction set's kernel/engine.c) */
bool wasm_runs_mm(unsigned int cpu, struct mm_struct *mm);

static void wasm_flush_here(void *info)
{
	struct wasm_flush *f = info;
	unsigned int cpu = smp_processor_id();
	unsigned long a;

	if (!READ_ONCE(wasm_vcpu_made[cpu]))
		return;
	if (!f->mm) {
		tm_vcpu_flush(TM_FLUSH_ALL, 0);
		return;
	}
	if (!wasm_runs_mm(cpu, f->mm))
		return;
	if (!f->end || (f->end - f->start) >> PAGE_SHIFT > WASM_FLUSH_PAGES) {
		tm_vcpu_flush(TM_FLUSH_NONGLOBAL, 0);
		return;
	}
	for (a = f->start & PAGE_MASK; a < f->end; a += PAGE_SIZE)
		tm_vcpu_flush(TM_FLUSH_PAGE, a);
}

static void wasm_flush_cpus(struct wasm_flush *f)
{
	if (f->mm)
		on_each_cpu_mask(mm_cpumask(f->mm), wasm_flush_here, f, true);
	else
		on_each_cpu(wasm_flush_here, f, true);
}

void flush_tlb_all(void)
{
	struct wasm_flush f = {};

	wasm_flush_cpus(&f);
}

void flush_tlb_mm(struct mm_struct *mm)
{
	struct wasm_flush f = { .mm = mm };

	wasm_flush_cpus(&f);
}

void flush_tlb_page(struct vm_area_struct *vma, unsigned long addr)
{
	struct wasm_flush f = { .mm = vma->vm_mm, .start = addr, .end = addr + PAGE_SIZE };

	wasm_flush_cpus(&f);
}

void flush_tlb_range(struct vm_area_struct *vma, unsigned long start,
		     unsigned long end)
{
	struct wasm_flush f = { .mm = vma->vm_mm, .start = start, .end = end };

	wasm_flush_cpus(&f);
}

/* the processor's page tables are the task's own at each entry to user mode (its CR3 or TTBR0) */
void wasm_switch_mm(struct mm_struct *next)
{
}
