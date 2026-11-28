/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The bits of x86-64's page table entries (Intel SDM vol. 3, 4.5, table 4-19).
 * The engine walks these tables as an x86-64 processor does: an entry that is
 * present (P) is read by its architectural bits, and the engine sets accessed
 * (A) and dirty (D) as the processor does. An entry that is not present is the
 * kernel's alone: the processor ignores its other bits, and so does the engine.
 */
#ifndef _ASM_WASM_X86_64_PGTABLE_BITS_H
#define _ASM_WASM_X86_64_PGTABLE_BITS_H

#include <linux/const.h>

#define _PAGE_BIT_PRESENT	0	/* P */
#define _PAGE_BIT_RW		1	/* writable */
#define _PAGE_BIT_USER		2	/* US: user mode may access */
#define _PAGE_BIT_PWT		3
#define _PAGE_BIT_PCD		4
#define _PAGE_BIT_ACCESSED	5	/* A: set by the processor */
#define _PAGE_BIT_DIRTY		6	/* D: set by the processor (leaf) */
#define _PAGE_BIT_PSE		7	/* PS: a large page (not a leaf at PTE) */
#define _PAGE_BIT_GLOBAL	8	/* G */
#define _PAGE_BIT_SPECIAL	9	/* software (ignored by the processor) */
#define _PAGE_BIT_NX		63	/* XD: not executable */

#define _PAGE_PRESENT	(_AT(u64, 1) << _PAGE_BIT_PRESENT)
#define _PAGE_RW	(_AT(u64, 1) << _PAGE_BIT_RW)
#define _PAGE_USER	(_AT(u64, 1) << _PAGE_BIT_USER)
#define _PAGE_PWT	(_AT(u64, 1) << _PAGE_BIT_PWT)
#define _PAGE_PCD	(_AT(u64, 1) << _PAGE_BIT_PCD)
#define _PAGE_ACCESSED	(_AT(u64, 1) << _PAGE_BIT_ACCESSED)
#define _PAGE_DIRTY	(_AT(u64, 1) << _PAGE_BIT_DIRTY)
#define _PAGE_PSE	(_AT(u64, 1) << _PAGE_BIT_PSE)
#define _PAGE_GLOBAL	(_AT(u64, 1) << _PAGE_BIT_GLOBAL)
#define _PAGE_SPECIAL	(_AT(u64, 1) << _PAGE_BIT_SPECIAL)
#define _PAGE_NX	(_AT(u64, 1) << _PAGE_BIT_NX)

/*
 * Not present, but kept for the task (PROT_NONE): the processor faults on it
 * as on any entry that is not present. As x86, the global bit, which means
 * nothing in an entry that is not present.
 */
#define _PAGE_PROTNONE	_PAGE_GLOBAL

/* the physical address of the page or of the next table: bits 12..51 */
#define PTE_PFN_MASK	(((_AT(u64, 1) << 52) - 1) & ~((_AT(u64, 1) << 12) - 1))

/* an entry for a next-level table (as x86's _KERNPG_TABLE | _PAGE_USER) */
#define _PAGE_TABLE	(_PAGE_PRESENT | _PAGE_RW | _PAGE_USER | _PAGE_ACCESSED | _PAGE_DIRTY)

/* the bits pte_modify() keeps */
#define _PAGE_CHG_MASK	(PTE_PFN_MASK | _PAGE_PCD | _PAGE_PWT | _PAGE_SPECIAL | \
			 _PAGE_ACCESSED | _PAGE_DIRTY)

/*
 * A swapped-out page's entry (not present, so the kernel's own format: not
 * x86's, which inverts the offset against L1TF, a flaw of x86 processors that
 * the engine does not have): the swap type in bits 1..5, exclusive in bit 7,
 * the offset where the page frame number is. Bit 8 stays clear, so that it is
 * not taken for PROT_NONE.
 */
#define WASM_SWP_TYPE_SHIFT		1
#define WASM_SWP_TYPE_BITS		5
#define _PAGE_SWP_EXCLUSIVE	_PAGE_PSE
#define WASM_SWP_OFFSET_SHIFT	12

#endif
