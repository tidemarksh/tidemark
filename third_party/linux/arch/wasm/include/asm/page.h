/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The kernel's memory is linear memory as it is: a physical address is a place
 * in the guest's memory, and the kernel reaches it there (the direct map at 0;
 * nothing translates the kernel's own reads and writes). Page tables translate
 * the user programs' addresses only, in their instruction set's format.
 */
#ifndef _ASM_WASM_PAGE_H
#define _ASM_WASM_PAGE_H

#include <vdso/page.h>

#define PAGE_OFFSET		0UL

#ifndef __ASSEMBLY__

#include <asm/pgtable-types.h>

#define clear_page(page)	__builtin_memset((page), 0, PAGE_SIZE)
#define copy_page(to, from)	__builtin_memcpy((to), (from), PAGE_SIZE)
#define copy_user_page(to, from, vaddr, pg)	copy_page(to, from)

typedef struct page *pgtable_t;

#define __pa(x)			((unsigned long)(x))
#define __va(x)			((void *)(unsigned long)(x))
#define __pa_symbol(x)		__pa(x)
#define phys_to_virt(x)		__va(x)
#define virt_to_phys(x)		__pa(x)

#define ARCH_PFN_OFFSET		0UL
#define virt_to_pfn(kaddr)	(__pa(kaddr) >> PAGE_SHIFT)
#define pfn_to_virt(pfn)	__va((unsigned long)(pfn) << PAGE_SHIFT)
#define virt_to_page(kaddr)	pfn_to_page(virt_to_pfn(kaddr))
#define page_to_virt(page)	pfn_to_virt(page_to_pfn(page))
#define virt_addr_valid(kaddr)	pfn_valid(virt_to_pfn(kaddr))

#include <asm-generic/memory_model.h>
#include <asm-generic/getorder.h>

#endif /* !__ASSEMBLY__ */

#endif
