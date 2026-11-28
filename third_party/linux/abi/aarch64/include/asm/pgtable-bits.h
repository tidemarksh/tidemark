/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The bits of AArch64's page table entries (VMSAv8-64, 4 KiB granule: Arm ARM
 * D8.3), with the kernel's software bits where arm64's are
 * (arch/arm64/include/asm/pgtable-hwdef.h, pgtable-prot.h). The engine walks
 * them as an Armv8.0 processor without the hardware update of the access and
 * dirty flags does: an entry without AF faults (an access flag fault), a write
 * through one with AP[2] (read-only) faults. As arm64 on such a processor,
 * the kernel keeps "writable" (PTE_WRITE, where the DBM bit is) and "dirty"
 * (PTE_DIRTY) itself, and clears AP[2] when an entry is both.
 */
#ifndef _ASM_WASM_AARCH64_PGTABLE_BITS_H
#define _ASM_WASM_AARCH64_PGTABLE_BITS_H

#include <linux/const.h>

#define PTE_VALID		(_AT(u64, 1) << 0)
#define PTE_TYPE_PAGE		(_AT(u64, 3) << 0)	/* a page (level 3) */
#define PMD_TYPE_TABLE		(_AT(u64, 3) << 0)	/* a next table (levels 0..2) */
#define PTE_ATTRINDX(t)		(_AT(u64, (t)) << 2)	/* MAIR_EL1's: 0 normal memory */
#define PTE_USER		(_AT(u64, 1) << 6)	/* AP[1]: EL0 may access */
#define PTE_RDONLY		(_AT(u64, 1) << 7)	/* AP[2] */
#define PTE_SHARED		(_AT(u64, 3) << 8)	/* inner shareable */
#define PTE_AF			(_AT(u64, 1) << 10)
#define PTE_NG			(_AT(u64, 1) << 11)
#define PTE_PXN			(_AT(u64, 1) << 53)
#define PTE_UXN			(_AT(u64, 1) << 54)

/* the kernel's: writable (DBM's place, which this processor ignores), dirty, special (software bits) */
#define PTE_WRITE		(_AT(u64, 1) << 51)
#define PTE_DIRTY		(_AT(u64, 1) << 55)
#define PTE_SPECIAL		(_AT(u64, 1) << 56)
/* not valid, but kept for the task (PROT_NONE), as arm64's: nG without VALID */
#define PTE_PRESENT_INVALID	PTE_NG
/* a swapped-out page's: exclusive (only where VALID and PRESENT_INVALID are clear) */
#define PTE_SWP_EXCLUSIVE	(_AT(u64, 1) << 2)

/* the physical address of the page or of the next table: bits 12..47 */
#define PTE_PFN_MASK		(((_AT(u64, 1) << 48) - 1) & ~((_AT(u64, 1) << 12) - 1))

/* as arm64's _PAGE_DEFAULT: a page of normal memory, accessed, inner shareable */
#define _PAGE_DEFAULT		(PTE_TYPE_PAGE | PTE_AF | PTE_SHARED | PTE_ATTRINDX(0))

/* a swapped-out page's entry (arm64's): the type in bits 6..10, the offset from bit 12 */
#define WASM_SWP_TYPE_SHIFT	6
#define WASM_SWP_TYPE_BITS	5
#define WASM_SWP_OFFSET_SHIFT	12
#define WASM_SWP_OFFSET_BITS	50

#endif
