/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Page tables are pages of the kernel's memory, at their physical address; an
 * upper level's entry for the next table is the instruction set's
 * (wasm_table_entry(), asm/pgtable-isa.h).
 */
#ifndef _ASM_WASM_PGALLOC_H
#define _ASM_WASM_PGALLOC_H

#include <linux/mm.h>
#include <asm-generic/pgalloc.h>

static inline void pmd_populate_kernel(struct mm_struct *mm, pmd_t *pmd,
				       pte_t *pte)
{
	set_pmd(pmd, __pmd(wasm_table_entry(__pa(pte))));
}

static inline void pmd_populate(struct mm_struct *mm, pmd_t *pmd,
				pgtable_t pte)
{
	set_pmd(pmd, __pmd(wasm_table_entry(page_to_phys(pte))));
}

static inline void pud_populate(struct mm_struct *mm, pud_t *pud, pmd_t *pmd)
{
	set_pud(pud, __pud(wasm_table_entry(__pa(pmd))));
}

static inline void p4d_populate(struct mm_struct *mm, p4d_t *p4d, pud_t *pud)
{
	set_p4d(p4d, __p4d(wasm_table_entry(__pa(pud))));
}

/*
 * A new address space's top table maps none of the kernel's memory; the
 * instruction set may map tables of the processors there (x86-64's GDT:
 * wasm_isa_pgd_init).
 */
static inline pgd_t *pgd_alloc(struct mm_struct *mm)
{
	pgd_t *pgd = __pgd_alloc(mm, 0);

	if (pgd)
		wasm_isa_pgd_init(pgd);
	return pgd;
}

#define __pte_free_tlb(tlb, pte, addr)	tlb_remove_ptdesc((tlb), page_ptdesc(pte))
#define __pmd_free_tlb(tlb, pmd, addr)	tlb_remove_ptdesc((tlb), virt_to_ptdesc(pmd))
#define __pud_free_tlb(tlb, pud, addr)	tlb_remove_ptdesc((tlb), virt_to_ptdesc(pud))

#endif
