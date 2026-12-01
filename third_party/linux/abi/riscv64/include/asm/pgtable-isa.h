/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The entries of RISC-V's page tables, as riscv's kernel makes and reads them
 * (arch/riscv/include/asm/pgtable.h; the bits: asm/pgtable-bits.h). Sv48: four
 * levels of 512 entries for 48-bit addresses through satp; the fifth level
 * (P4D) is folded. The page number of an entry is at bit 10, not at the
 * address's place: every level's *_pfn takes it.
 */
#ifndef _ASM_WASM_RISCV64_PGTABLE_ISA_H
#define _ASM_WASM_RISCV64_PGTABLE_ISA_H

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

/* as riscv's (arch/riscv/include/asm/pgtable.h) */
#define PAGE_NONE		__pgprot(_PAGE_PROT_NONE | _PAGE_READ)
#define PAGE_READ		__pgprot(_PAGE_BASE | _PAGE_READ)
#define PAGE_WRITE		__pgprot(_PAGE_BASE | _PAGE_READ | _PAGE_WRITE)
#define PAGE_EXEC		__pgprot(_PAGE_BASE | _PAGE_EXEC)
#define PAGE_READ_EXEC		__pgprot(_PAGE_BASE | _PAGE_READ | _PAGE_EXEC)
#define PAGE_WRITE_EXEC		__pgprot(_PAGE_BASE | _PAGE_READ | _PAGE_EXEC | _PAGE_WRITE)
/* (a private writable mapping is read-only until copied on write, as riscv's protection_map) */
#define PAGE_COPY		PAGE_READ
#define PAGE_COPY_EXEC		PAGE_READ_EXEC
#define PAGE_SHARED		PAGE_WRITE
#define PAGE_SHARED_EXEC	PAGE_WRITE_EXEC
#define PAGE_KERNEL		__pgprot(_PAGE_PRESENT | _PAGE_READ | _PAGE_WRITE | \
					 _PAGE_ACCESSED | _PAGE_DIRTY | _PAGE_GLOBAL)
#define PAGE_KERNEL_RO		__pgprot(pgprot_val(PAGE_KERNEL) & ~_PAGE_WRITE)
#define PAGE_KERNEL_EXEC	__pgprot(pgprot_val(PAGE_KERNEL) | _PAGE_EXEC)

static inline pte_t pte_set(pte_t pte, u64 b)	{ return __pte(pte_val(pte) | b); }
static inline pte_t pte_clr(pte_t pte, u64 b)	{ return __pte(pte_val(pte) & ~b); }

static inline int pte_present(pte_t pte)
{
	return pte_val(pte) & (_PAGE_PRESENT | _PAGE_PROT_NONE);
}

static inline int pte_none(pte_t pte)
{
	return !pte_val(pte);
}

static inline unsigned long pte_pfn(pte_t pte)
{
	return (pte_val(pte) & PTE_PFN_MASK) >> _PAGE_PFN_SHIFT;
}

static inline pte_t pfn_pte(unsigned long pfn, pgprot_t prot)
{
	return __pte(((u64)pfn << _PAGE_PFN_SHIFT) | pgprot_val(prot));
}
/* (the next page's entry: the number one more, at its place) */
#define PFN_PTE_SHIFT	_PAGE_PFN_SHIFT

static inline int pte_write(pte_t pte)		{ return !!(pte_val(pte) & _PAGE_WRITE); }
static inline int pte_dirty(pte_t pte)		{ return !!(pte_val(pte) & _PAGE_DIRTY); }
static inline int pte_young(pte_t pte)		{ return !!(pte_val(pte) & _PAGE_ACCESSED); }
static inline int pte_special(pte_t pte)	{ return !!(pte_val(pte) & _PAGE_SPECIAL); }
static inline int pte_exec(pte_t pte)		{ return !!(pte_val(pte) & _PAGE_EXEC); }

static inline pte_t pte_mkdirty(pte_t pte)	{ return pte_set(pte, _PAGE_DIRTY); }
static inline pte_t pte_mkclean(pte_t pte)	{ return pte_clr(pte, _PAGE_DIRTY); }
static inline pte_t pte_mkwrite_novma(pte_t pte) { return pte_set(pte, _PAGE_WRITE); }
static inline pte_t pte_wrprotect(pte_t pte)	{ return pte_clr(pte, _PAGE_WRITE); }
static inline pte_t pte_mkold(pte_t pte)	{ return pte_clr(pte, _PAGE_ACCESSED); }
static inline pte_t pte_mkyoung(pte_t pte)	{ return pte_set(pte, _PAGE_ACCESSED); }
static inline pte_t pte_mkspecial(pte_t pte)	{ return pte_set(pte, _PAGE_SPECIAL); }

/* (as riscv's _PAGE_CHG_MASK: the page, accessed, dirty and special stay; the protection is the new one's) */
static inline pte_t pte_modify(pte_t pte, pgprot_t prot)
{
	const u64 mask = _PAGE_PRESENT | _PAGE_READ | _PAGE_WRITE | _PAGE_EXEC |
			 _PAGE_USER | _PAGE_GLOBAL;

	return __pte((pte_val(pte) & ~mask) | pgprot_val(prot));
}

/*
 * The kernel's access to a user page through `ptep` (arch/wasm/mm/uaccess.c),
 * as the program's would pass on this processor: valid, the user's, accessed,
 * readable, and for a write writable and dirty. It sets nothing: where the
 * processor would fault, the kernel faults the page in.
 */
static inline bool wasm_user_pte_access(pte_t *ptep, pte_t pte, bool write)
{
	u64 v = pte_val(pte);
	u64 need = _PAGE_PRESENT | _PAGE_USER | _PAGE_ACCESSED | _PAGE_READ;

	if (write)
		need |= _PAGE_WRITE | _PAGE_DIRTY;
	return (v & need) == need;
}

/* an upper level's entry for the next table, at physical address pa */
static inline u64 wasm_table_entry(phys_addr_t pa)
{
	return ((u64)pa >> PAGE_SHIFT) << _PAGE_PFN_SHIFT | _PAGE_TABLE;
}

/* the upper levels: an entry points to the next table, or is empty */
#define WASM_TABLE_LEVEL(lvl, next)						\
static inline int lvl##_none(lvl##_t e)		{ return !lvl##_val(e); }	\
static inline int lvl##_present(lvl##_t e)	{ return lvl##_val(e) & _PAGE_PRESENT; } \
static inline int lvl##_bad(lvl##_t e)							\
{											\
	return (lvl##_val(e) & (_PAGE_PRESENT | _PAGE_LEAF)) != _PAGE_TABLE;		\
}											\
static inline int lvl##_leaf(lvl##_t e)		{ return 0; }			\
static inline unsigned long lvl##_pfn(lvl##_t e)					\
{											\
	return (lvl##_val(e) & PTE_PFN_MASK) >> _PAGE_PFN_SHIFT;			\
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
	return pte_val(pte) & _PAGE_SWP_EXCLUSIVE;
}
static inline pte_t pte_swp_mkexclusive(pte_t pte)
{
	return pte_set(pte, _PAGE_SWP_EXCLUSIVE);
}
static inline pte_t pte_swp_clear_exclusive(pte_t pte)
{
	return pte_clr(pte, _PAGE_SWP_EXCLUSIVE);
}

/* (no tables of the processor's in the address spaces: x86-64 maps its GDTs) */
static inline void wasm_isa_pgd_init(pgd_t *pgd) { }

#endif /* !__ASSEMBLY__ */

#endif
