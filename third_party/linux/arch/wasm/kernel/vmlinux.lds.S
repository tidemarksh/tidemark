/* SPDX-License-Identifier: GPL-2.0 */
/*
 * The kernel's data in linear memory. The kernel's code is wasm functions,
 * which are not in memory: the code sections match nothing, and the symbols
 * around them only mark a place.
 */
#define RO_EXCEPTION_TABLE_ALIGN 4
#include <asm/page.h>
#include <asm/cache.h>
#include <asm/thread_info.h>
#include <asm-generic/vmlinux.lds.h>

OUTPUT_ARCH(wasm)
jiffies = jiffies_64;

SECTIONS
{
	/* page 0 stays empty: a null pointer points at nothing that is used */
	. = PAGE_SIZE;
	_text = .;
	_stext = .;
	.text : {
		TEXT_TEXT
		SCHED_TEXT
		LOCK_TEXT
		IRQENTRY_TEXT
		SOFTIRQENTRY_TEXT
	}
	_etext = .;

	RO_DATA(PAGE_SIZE)
	RO_EXCEPTION_TABLE
	_sdata = .;
	RW_DATA(L1_CACHE_BYTES, PAGE_SIZE, THREAD_SIZE)
	_edata = .;

	. = ALIGN(PAGE_SIZE);
	__init_begin = .;
	INIT_TEXT_SECTION(PAGE_SIZE)
	INIT_DATA_SECTION(16)
	PERCPU_SECTION(L1_CACHE_BYTES)
	. = ALIGN(PAGE_SIZE);
	__init_end = .;

	BSS_SECTION(0, 0, 0)
	_end = .;

	STABS_DEBUG
	DWARF_DEBUG
	ELF_DETAILS
	MODINFO
	DISCARDS
}
