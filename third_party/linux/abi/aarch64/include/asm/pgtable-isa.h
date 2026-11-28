/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The entries of AArch64's page tables, as arm64's kernel makes and reads them
 * (arch/arm64/include/asm/pgtable.h; the bits: asm/pgtable-bits.h). Four
 * levels of 512 entries for 48-bit addresses through TTBR0_EL1; the fifth
 * level (P4D) is folded.
 */
#ifndef _ASM_WASM_AARCH64_PGTABLE_ISA_H
#define _ASM_WASM_AARCH64_PGTABLE_ISA_H

#include <asm/pgtable-bits.h>

#define PGDIR_SHIFT	39
#define PUD_SHIFT	30
#define PMD_SHIFT	21
#define PTRS_PER_PGD	512
#define PTRS_PER_PUD	512
#define PTRS_PER_PMD	512
#define PTRS_PER_PTE	512

#define PMD_SIZE	(_AC(1, UL) << PMD_SHIFT)
#define PMD_MASK	(~(PMD_SIZE - 1))
#define PUD_SIZE	(_AC(1, UL) << PUD_SHIFT)
#define PUD_MASK	(~(PUD_SIZE - 1))
#define PGDIR_SIZE	(_AC(1, UL) << PGDIR_SHIFT)
#define PGDIR_MASK	(~(PGDIR_SIZE - 1))

#ifndef __ASSEMBLY__

/* as arm64's (arch/arm64/include/asm/pgtable-prot.h; no BTI, no EPAN) */
#define PAGE_NONE		__pgprot((_PAGE_DEFAULT & ~PTE_VALID) | PTE_PRESENT_INVALID | \
					 PTE_RDONLY | PTE_NG | PTE_PXN | PTE_UXN)
#define PAGE_SHARED		__pgprot(_PAGE_DEFAULT | PTE_USER | PTE_RDONLY | PTE_NG | \
					 PTE_PXN | PTE_UXN | PTE_WRITE)
#define PAGE_SHARED_EXEC	__pgprot(_PAGE_DEFAULT | PTE_USER | PTE_RDONLY | PTE_NG | \
					 PTE_PXN | PTE_WRITE)
#define PAGE_READONLY		__pgprot(_PAGE_DEFAULT | PTE_USER | PTE_RDONLY | PTE_NG | \
					 PTE_PXN | PTE_UXN)
#define PAGE_READONLY_EXEC	__pgprot(_PAGE_DEFAULT | PTE_USER | PTE_RDONLY | PTE_NG | PTE_PXN)
/* (a private writable mapping is read-only until copied on write, as arm64's protection_map) */
#define PAGE_COPY		PAGE_READONLY
#define PAGE_COPY_EXEC		PAGE_READONLY_EXEC
#define PAGE_KERNEL		__pgprot(_PAGE_DEFAULT | PTE_PXN | PTE_UXN | PTE_WRITE | PTE_DIRTY)
#define PAGE_KERNEL_RO		__pgprot(_PAGE_DEFAULT | PTE_PXN | PTE_UXN | PTE_RDONLY | PTE_DIRTY)
#define PAGE_KERNEL_EXEC	__pgprot(_PAGE_DEFAULT | PTE_UXN | PTE_WRITE | PTE_DIRTY)

static inline pte_t pte_set(pte_t pte, u64 b)	{ return __pte(pte_val(pte) | b); }
static inline pte_t pte_clr(pte_t pte, u64 b)	{ return __pte(pte_val(pte) & ~b); }

static inline int pte_valid(pte_t pte)		{ return pte_val(pte) & PTE_VALID; }

static inline int pte_present(pte_t pte)
{
	return pte_valid(pte) ||
	       (pte_val(pte) & (PTE_VALID | PTE_PRESENT_INVALID)) == PTE_PRESENT_INVALID;
}

static inline int pte_none(pte_t pte)
{
	return !pte_val(pte);
}

static inline unsigned long pte_pfn(pte_t pte)
{
	return (pte_val(pte) & PTE_PFN_MASK) >> PAGE_SHIFT;
}

static inline pte_t pfn_pte(unsigned long pfn, pgprot_t prot)
{
	return __pte(((u64)pfn << PAGE_SHIFT) | pgprot_val(prot));
}
#define PFN_PTE_SHIFT	PAGE_SHIFT

/* (arm64's: dirty is the software bit, or writable with AP[2] clear) */
static inline int pte_write(pte_t pte)		{ return !!(pte_val(pte) & PTE_WRITE); }
static inline int pte_sw_dirty(pte_t pte)	{ return !!(pte_val(pte) & PTE_DIRTY); }
static inline int pte_hw_dirty(pte_t pte)	{ return pte_write(pte) && !(pte_val(pte) & PTE_RDONLY); }
static inline int pte_dirty(pte_t pte)		{ return pte_sw_dirty(pte) || pte_hw_dirty(pte); }
static inline int pte_young(pte_t pte)		{ return !!(pte_val(pte) & PTE_AF); }
static inline int pte_special(pte_t pte)	{ return !!(pte_val(pte) & PTE_SPECIAL); }
static inline int pte_exec(pte_t pte)		{ return !(pte_val(pte) & PTE_UXN); }

static inline pte_t pte_mkdirty(pte_t pte)
{
	pte = pte_set(pte, PTE_DIRTY);
	return pte_write(pte) ? pte_clr(pte, PTE_RDONLY) : pte;
}

static inline pte_t pte_mkclean(pte_t pte)
{
	return pte_set(pte_clr(pte, PTE_DIRTY), PTE_RDONLY);
}

static inline pte_t pte_mkwrite_novma(pte_t pte)
{
	pte = pte_set(pte, PTE_WRITE);
	return pte_sw_dirty(pte) ? pte_clr(pte, PTE_RDONLY) : pte;
}

static inline pte_t pte_wrprotect(pte_t pte)
{
	/* (a page the processor's write made dirty keeps it as the software bit) */
	if (pte_hw_dirty(pte))
		pte = pte_set(pte, PTE_DIRTY);
	return pte_set(pte_clr(pte, PTE_WRITE), PTE_RDONLY);
}

static inline pte_t pte_mkold(pte_t pte)	{ return pte_clr(pte, PTE_AF); }
static inline pte_t pte_mkyoung(pte_t pte)	{ return pte_set(pte, PTE_AF); }
static inline pte_t pte_mkspecial(pte_t pte)	{ return pte_set(pte, PTE_SPECIAL); }

static inline pte_t pte_modify(pte_t pte, pgprot_t prot)
{
	const u64 mask = PTE_USER | PTE_PXN | PTE_UXN | PTE_RDONLY |
			 PTE_PRESENT_INVALID | PTE_VALID | PTE_WRITE |
			 PTE_ATTRINDX(7);

	if (pte_hw_dirty(pte))
		pte = pte_set(pte, PTE_DIRTY);
	pte = __pte((pte_val(pte) & ~mask) | (pgprot_val(prot) & mask));
	return pte_sw_dirty(pte) ? pte_mkdirty(pte) : pte;
}

/*
 * The kernel's access to a user page through `ptep` (arch/wasm/mm/uaccess.c),
 * as the program's would pass on this processor: valid, the user's, accessed,
 * and for a write not read-only. It sets nothing: where the processor would
 * fault, the kernel faults the page in (the access flag, the dirty state).
 */
static inline bool wasm_user_pte_access(pte_t *ptep, pte_t pte, bool write)
{
	u64 v = pte_val(pte);

	return (v & (PTE_VALID | PTE_USER | PTE_AF)) == (PTE_VALID | PTE_USER | PTE_AF) &&
	       !(write && (v & PTE_RDONLY));
}

/* an upper level's entry for the next table, at physical address pa */
static inline u64 wasm_table_entry(phys_addr_t pa)
{
	return pa | PMD_TYPE_TABLE;
}

/* the upper levels: an entry points to the next table, or is empty */
#define WASM_TABLE_LEVEL(lvl, next)						\
static inline int lvl##_none(lvl##_t e)		{ return !lvl##_val(e); }	\
static inline int lvl##_present(lvl##_t e)	{ return lvl##_val(e) & PTE_VALID; } \
static inline int lvl##_bad(lvl##_t e)							\
{											\
	return (lvl##_val(e) & ~PTE_PFN_MASK) != PMD_TYPE_TABLE;			\
}											\
static inline int lvl##_leaf(lvl##_t e)		{ return 0; }			\
static inline unsigned long lvl##_pfn(lvl##_t e)					\
{											\
	return (lvl##_val(e) & PTE_PFN_MASK) >> PAGE_SHIFT;				\
}

WASM_TABLE_LEVEL(pmd, pte)
WASM_TABLE_LEVEL(pud, pmd)
WASM_TABLE_LEVEL(p4d, pud)
#define pmd_leaf pmd_leaf
#define pud_leaf pud_leaf
#define p4d_leaf p4d_leaf

#undef WASM_TABLE_LEVEL

#define __swp_type(x)		(((x).val >> WASM_SWP_TYPE_SHIFT) & ((1UL << WASM_SWP_TYPE_BITS) - 1))
#define __swp_offset(x)		(((x).val >> WASM_SWP_OFFSET_SHIFT) & ((1UL << WASM_SWP_OFFSET_BITS) - 1))
#define __swp_entry(type, offset)					\
	((swp_entry_t) { ((u64)(type) << WASM_SWP_TYPE_SHIFT) |		\
			 ((u64)(offset) << WASM_SWP_OFFSET_SHIFT) })
#define __pte_to_swp_entry(pte)	((swp_entry_t) { pte_val(pte) })
#define __swp_entry_to_pte(x)	__pte((x).val)

static inline bool pte_swp_exclusive(pte_t pte)
{
	return pte_val(pte) & PTE_SWP_EXCLUSIVE;
}
static inline pte_t pte_swp_mkexclusive(pte_t pte)
{
	return pte_set(pte, PTE_SWP_EXCLUSIVE);
}
static inline pte_t pte_swp_clear_exclusive(pte_t pte)
{
	return pte_clr(pte, PTE_SWP_EXCLUSIVE);
}

/* (no tables of the processor's in the address spaces: x86-64 maps its GDTs) */
static inline void wasm_isa_pgd_init(pgd_t *pgd) { }

#endif /* !__ASSEMBLY__ */

#endif
