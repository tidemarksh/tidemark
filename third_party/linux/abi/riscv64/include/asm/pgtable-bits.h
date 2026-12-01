/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The bits of RISC-V's page table entries (Sv48), with the kernel's software
 * bits where riscv's are (arch/riscv/include/asm/pgtable-bits.h). The engine
 * walks them as a processor with Svade does: an entry without A faults, a
 * write through one without D faults, and the kernel sets them (as riscv on
 * such a processor: handle_pte_fault's pte_mkyoung, pte_mkdirty).
 */
#ifndef _ASM_WASM_RISCV64_PGTABLE_BITS_H
#define _ASM_WASM_RISCV64_PGTABLE_BITS_H

#include <linux/const.h>

#define _PAGE_PRESENT		(_AT(u64, 1) << 0)	/* V */
#define _PAGE_READ		(_AT(u64, 1) << 1)
#define _PAGE_WRITE		(_AT(u64, 1) << 2)
#define _PAGE_EXEC		(_AT(u64, 1) << 3)
#define _PAGE_USER		(_AT(u64, 1) << 4)
#define _PAGE_GLOBAL		(_AT(u64, 1) << 5)
#define _PAGE_ACCESSED		(_AT(u64, 1) << 6)
#define _PAGE_DIRTY		(_AT(u64, 1) << 7)
/* the kernel's (RSW, the bits the processor leaves to software) */
#define _PAGE_SPECIAL		(_AT(u64, 1) << 8)

/* a next table: valid, none of R, W, X */
#define _PAGE_TABLE		_PAGE_PRESENT
#define _PAGE_LEAF		(_PAGE_READ | _PAGE_WRITE | _PAGE_EXEC)
/* not valid, but kept for the task (PROT_NONE), as riscv's: G without V (a user page is never global) */
#define _PAGE_PROT_NONE		_PAGE_GLOBAL
/* a swapped-out page's: exclusive (where X is; V and PROT_NONE clear) */
#define _PAGE_SWP_EXCLUSIVE	(_AT(u64, 1) << 3)

/* the physical page number: bits 10..53 */
#define _PAGE_PFN_SHIFT		10
#define PTE_PFN_MASK		(((_AT(u64, 1) << 54) - 1) & ~((_AT(u64, 1) << _PAGE_PFN_SHIFT) - 1))

/* as riscv's _PAGE_BASE: valid, accessed, the user's */
#define _PAGE_BASE		(_PAGE_PRESENT | _PAGE_ACCESSED | _PAGE_USER)

/* a swapped-out page's entry (riscv's): the type in bits 7..11, the offset from bit 12 */
#define WASM_SWP_TYPE_SHIFT	7
#define WASM_SWP_TYPE_BITS	5
#define WASM_SWP_OFFSET_SHIFT	12
#define WASM_SWP_OFFSET_BITS	42

#endif
