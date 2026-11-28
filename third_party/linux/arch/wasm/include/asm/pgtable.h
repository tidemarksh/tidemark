/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The page tables of the user programs, in their instruction set's format
 * (asm/pgtable-isa.h of arch/wasm-abi/<isa>). The kernel's own addresses are
 * not translated (asm/page.h): its tables (swapper_pg_dir) map no kernel
 * memory, and are the user tables' template only.
 */
#ifndef _ASM_WASM_PGTABLE_H
#define _ASM_WASM_PGTABLE_H

#include <asm/page.h>
#include <asm-generic/pgtable-nop4d.h>
#include <asm/pgtable-isa.h>

#ifndef __ASSEMBLY__

#include <linux/mmdebug.h>

struct mm_struct;
struct vm_area_struct;
struct vm_fault;

#define FIRST_USER_ADDRESS	0UL

/*
 * The kernel reaches all of memory at its physical address; there is no
 * other kernel address space. vmalloc's area is above the guest's memory,
 * where nothing is.
 */
#define VMALLOC_START		(1UL << 40)
#define VMALLOC_END		(2UL << 40)

extern pgd_t swapper_pg_dir[PTRS_PER_PGD];

/* a page that a program may run becomes its code: the engine forgets what the kernel wrote over (mm/cacheflush.c) */
void wasm_sync_code(pte_t pte);

static inline void set_pte(pte_t *ptep, pte_t pte)
{
	if (pte_present(pte) && pte_exec(pte) && !pte_special(pte))
		wasm_sync_code(pte);
	WRITE_ONCE(*ptep, pte);
}
#define set_pte set_pte

static inline void pte_clear(struct mm_struct *mm, unsigned long addr,
			     pte_t *ptep)
{
	set_pte(ptep, __pte(0));
}

#define WASM_SET_LEVEL(lvl)						\
static inline void set_##lvl(lvl##_t *p, lvl##_t e)			\
{									\
	WRITE_ONCE(*p, e);						\
}									\
static inline void lvl##_clear(lvl##_t *p)				\
{									\
	set_##lvl(p, __##lvl(0));					\
}
WASM_SET_LEVEL(pmd)
WASM_SET_LEVEL(pud)
WASM_SET_LEVEL(p4d)
#undef WASM_SET_LEVEL

static inline unsigned long pmd_page_vaddr(pmd_t pmd)
{
	return (unsigned long)__va(pmd_val(pmd) & PTE_PFN_MASK);
}
#define pmd_page(pmd)		pfn_to_page(pmd_pfn(pmd))

static inline pmd_t *pud_pgtable(pud_t pud)
{
	return (pmd_t *)__va(pud_val(pud) & PTE_PFN_MASK);
}
#define pud_page(pud)		pfn_to_page(pud_pfn(pud))

static inline pud_t *p4d_pgtable(p4d_t p4d)
{
	return (pud_t *)__va(p4d_val(p4d) & PTE_PFN_MASK);
}
#define p4d_page(p4d)		pfn_to_page(p4d_pfn(p4d))

#define pte_page(pte)		pfn_to_page(pte_pfn(pte))
#define pte_pgprot(pte)		__pgprot(pte_val(pte) & ~PTE_PFN_MASK)

#define pte_ERROR(e)	pr_err("%s:%d: bad pte %016llx\n", __FILE__, __LINE__, (u64)pte_val(e))
#define pmd_ERROR(e)	pr_err("%s:%d: bad pmd %016llx\n", __FILE__, __LINE__, (u64)pmd_val(e))
#define pud_ERROR(e)	pr_err("%s:%d: bad pud %016llx\n", __FILE__, __LINE__, (u64)pud_val(e))
#define pgd_ERROR(e)	pr_err("%s:%d: bad pgd %016llx\n", __FILE__, __LINE__, (u64)pgd_val(e))

/* translations the engine keeps are dropped when the tables change (asm/tlbflush.h) */
static inline void update_mmu_cache_range(struct vm_fault *vmf,
		struct vm_area_struct *vma, unsigned long addr, pte_t *ptep,
		unsigned int nr)
{
}
#define update_mmu_cache(vma, addr, ptep) \
	update_mmu_cache_range(NULL, vma, addr, ptep, 1)

void paging_init(void);

#endif /* !__ASSEMBLY__ */

#endif
