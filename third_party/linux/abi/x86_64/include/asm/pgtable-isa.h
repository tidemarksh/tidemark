/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The entries of x86-64's page tables, as the kernel makes and reads them
 * (the bits: asm/pgtable-bits.h). Four levels of 512 entries; the fifth (P4D)
 * is folded.
 */
#ifndef _ASM_WASM_X86_64_PGTABLE_ISA_H
#define _ASM_WASM_X86_64_PGTABLE_ISA_H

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

#define __PP	_PAGE_PRESENT
#define __RW	_PAGE_RW
#define _USR	_PAGE_USER
#define ___A	_PAGE_ACCESSED
#define ___D	_PAGE_DIRTY
#define ___G	_PAGE_GLOBAL
#define __NX	_PAGE_NX

/* as x86's (arch/x86/include/asm/pgtable_types.h) */
#define PAGE_NONE		__pgprot(_PAGE_PROTNONE | ___A)
#define PAGE_SHARED		__pgprot(__PP | __RW | _USR | ___A | __NX)
#define PAGE_SHARED_EXEC	__pgprot(__PP | __RW | _USR | ___A)
#define PAGE_COPY_NOEXEC	__pgprot(__PP | _USR | ___A | __NX)
#define PAGE_COPY_EXEC		__pgprot(__PP | _USR | ___A)
#define PAGE_COPY		PAGE_COPY_NOEXEC
#define PAGE_READONLY		__pgprot(__PP | _USR | ___A | __NX)
#define PAGE_READONLY_EXEC	__pgprot(__PP | _USR | ___A)
#define PAGE_KERNEL		__pgprot(__PP | __RW | ___A | ___D | ___G | __NX)
#define PAGE_KERNEL_RO		__pgprot(__PP | ___A | ___D | ___G | __NX)
#define PAGE_KERNEL_EXEC	__pgprot(__PP | __RW | ___A | ___D | ___G)

static inline int pte_present(pte_t pte)
{
	return pte_val(pte) & (_PAGE_PRESENT | _PAGE_PROTNONE);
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

static inline int pte_write(pte_t pte)		{ return pte_val(pte) & _PAGE_RW; }
static inline int pte_dirty(pte_t pte)		{ return pte_val(pte) & _PAGE_DIRTY; }
static inline int pte_young(pte_t pte)		{ return pte_val(pte) & _PAGE_ACCESSED; }
static inline int pte_special(pte_t pte)	{ return pte_val(pte) & _PAGE_SPECIAL; }
static inline int pte_exec(pte_t pte)		{ return !(pte_val(pte) & _PAGE_NX); }

static inline pte_t pte_set(pte_t pte, u64 b)	{ return __pte(pte_val(pte) | b); }
static inline pte_t pte_clr(pte_t pte, u64 b)	{ return __pte(pte_val(pte) & ~b); }

static inline pte_t pte_wrprotect(pte_t pte)	{ return pte_clr(pte, _PAGE_RW); }
static inline pte_t pte_mkwrite_novma(pte_t pte){ return pte_set(pte, _PAGE_RW); }
static inline pte_t pte_mkclean(pte_t pte)	{ return pte_clr(pte, _PAGE_DIRTY); }
static inline pte_t pte_mkdirty(pte_t pte)	{ return pte_set(pte, _PAGE_DIRTY); }
static inline pte_t pte_mkold(pte_t pte)	{ return pte_clr(pte, _PAGE_ACCESSED); }
static inline pte_t pte_mkyoung(pte_t pte)	{ return pte_set(pte, _PAGE_ACCESSED); }
static inline pte_t pte_mkspecial(pte_t pte)	{ return pte_set(pte, _PAGE_SPECIAL); }

static inline pte_t pte_modify(pte_t pte, pgprot_t prot)
{
	return __pte((pte_val(pte) & _PAGE_CHG_MASK) |
		     (pgprot_val(prot) & ~_PAGE_CHG_MASK));
}

/*
 * The kernel's access to a user page through `ptep` (arch/wasm/mm/uaccess.c),
 * as the program's would pass: present, the user's, writable for a write; the
 * accessed and dirty bits set, as the processor sets them.
 */
static inline bool wasm_user_pte_access(pte_t *ptep, pte_t pte, bool write)
{
	u64 bits = _PAGE_ACCESSED | (write ? _PAGE_DIRTY : 0);

	if (!(pte_val(pte) & _PAGE_PRESENT) || !(pte_val(pte) & _PAGE_USER) ||
	    (write && !pte_write(pte)))
		return false;
	if ((pte_val(pte) & bits) != bits)
		__atomic_fetch_or(&pte_val(*ptep), bits, __ATOMIC_SEQ_CST);
	return true;
}

/* an upper level's entry for the next table, at physical address pa */
static inline u64 wasm_table_entry(phys_addr_t pa)
{
	return pa | _PAGE_TABLE;
}

/* the upper levels: an entry points to the next table, or is empty */
#define WASM_TABLE_LEVEL(lvl, next)						\
static inline int lvl##_none(lvl##_t e)		{ return !lvl##_val(e); }	\
static inline int lvl##_present(lvl##_t e)	{ return lvl##_val(e) & _PAGE_PRESENT; } \
static inline int lvl##_bad(lvl##_t e)							\
{											\
	return (lvl##_val(e) & ~PTE_PFN_MASK & ~(u64)_PAGE_NX) != _PAGE_TABLE;		\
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
#define __swp_offset(x)		((x).val >> WASM_SWP_OFFSET_SHIFT)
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

#endif /* !__ASSEMBLY__ */

/*
 * The processors' GDTs (kernel/engine.c), mapped for the kernel only in every
 * address space at WASM_GDT_AREA, as x86 maps its own: a 32-bit program's
 * segment loads read them.
 */
#define WASM_GDT_AREA	0xfffffe0000000000UL
#ifdef CONFIG_IA32_EMULATION
void wasm_isa_pgd_init(pgd_t *pgd);
#else
static inline void wasm_isa_pgd_init(pgd_t *pgd) { }
#endif

#endif
