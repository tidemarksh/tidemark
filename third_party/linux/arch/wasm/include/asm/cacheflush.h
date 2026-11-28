/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The engine keeps what it translated of the programs' code, by physical
 * page, as a processor keeps its instruction cache: what the kernel writes in
 * a page that becomes code is told to it, as arm64 makes its instruction
 * cache coherent (mm/cacheflush.c). A folio's PG_arch_1 (clear when it is
 * allocated, and when the kernel writes it: flush_dcache_folio) says the
 * engine was told since.
 */
#ifndef _ASM_WASM_CACHEFLUSH_H
#define _ASM_WASM_CACHEFLUSH_H

#include <linux/mm_types.h>

#define ARCH_IMPLEMENTS_FLUSH_DCACHE_PAGE 1
void flush_dcache_page(struct page *page);
void flush_dcache_folio(struct folio *folio);
#define flush_dcache_folio flush_dcache_folio

/* the kernel wrote len bytes in another process's page at vaddr (ptrace, process_vm_writev) */
void flush_icache_user_page(struct vm_area_struct *vma, struct page *page,
			    unsigned long vaddr, int len);
#define flush_icache_user_page flush_icache_user_page

#include <asm-generic/cacheflush.h>

#endif
