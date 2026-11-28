// SPDX-License-Identifier: GPL-2.0-only
/*
 * The engine's translations of code that the kernel wrote (asm/cacheflush.h):
 * a page mapped executable for a program whose folio the kernel wrote since
 * the engine was last told (or that is new) is told to the engine, once.
 * What a program writes itself, the engine sees: it runs the program.
 */
#include <linux/highmem.h>
#include <linux/mm.h>
#include <asm/cacheflush.h>
#include <asm/engine.h>

void wasm_sync_code(pte_t pte)
{
	struct folio *folio = page_folio(pte_page(pte));

	if (!test_bit(PG_arch_1, &folio->flags.f)) {
		tm_engine_written(PFN_PHYS(folio_pfn(folio)), folio_size(folio));
		set_bit(PG_arch_1, &folio->flags.f);
	}
}

void flush_dcache_folio(struct folio *folio)
{
	if (test_bit(PG_arch_1, &folio->flags.f))
		clear_bit(PG_arch_1, &folio->flags.f);
}
EXPORT_SYMBOL(flush_dcache_folio);

void flush_dcache_page(struct page *page)
{
	flush_dcache_folio(page_folio(page));
}
EXPORT_SYMBOL(flush_dcache_page);

void flush_icache_user_page(struct vm_area_struct *vma, struct page *page,
			    unsigned long vaddr, int len)
{
	tm_engine_written(page_to_phys(page) + offset_in_page(vaddr), len);
}
