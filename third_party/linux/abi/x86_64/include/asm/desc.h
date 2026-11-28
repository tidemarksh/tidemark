/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * x86's segment descriptors, as far as 32-bit programs need them: Linux's
 * GDT (arch/x86/include/asm/segment.h, the 64-bit kernel's), and the TLS
 * entries a program sets (struct user_desc: arch/x86/include/asm/desc.h).
 */
#ifndef _ASM_WASM_X86_64_DESC_H
#define _ASM_WASM_X86_64_DESC_H

#include <linux/types.h>
#include <asm/ldt.h>

#define GDT_ENTRY_KERNEL32_CS		1
#define GDT_ENTRY_KERNEL_CS		2
#define GDT_ENTRY_KERNEL_DS		3
#define GDT_ENTRY_DEFAULT_USER32_CS	4
#define GDT_ENTRY_DEFAULT_USER_DS	5
#define GDT_ENTRY_DEFAULT_USER_CS	6
#define GDT_ENTRY_TLS_MIN		12
#define GDT_ENTRY_TLS_MAX		14
#define GDT_ENTRY_TLS_ENTRIES		3
#define GDT_ENTRY_CPUNODE		15
#define GDT_ENTRIES			16

#define __USER32_CS	(GDT_ENTRY_DEFAULT_USER32_CS * 8 + 3)
#define __USER_DS	(GDT_ENTRY_DEFAULT_USER_DS * 8 + 3)
#define __USER_CS	(GDT_ENTRY_DEFAULT_USER_CS * 8 + 3)

/* a descriptor's base and limit (in its units) */
static inline u32 wasm_desc_base(u64 d)
{
	return (u32)((d >> 16) & 0xffffff) | (u32)((d >> 56) << 24);
}

static inline u32 wasm_desc_limit(u64 d)
{
	return (u32)(d & 0xffff) | (u32)(((d >> 48) & 0xf) << 16);
}

/* (as x86's LDT_empty and LDT_zero) */
static inline bool wasm_ldt_empty(const struct user_desc *info)
{
	return info->base_addr == 0 && info->limit == 0 &&
	       info->contents == 0 && info->read_exec_only == 1 &&
	       info->seg_32bit == 0 && info->limit_in_pages == 0 &&
	       info->seg_not_present == 1 && info->useable == 0;
}

static inline bool wasm_ldt_zero(const struct user_desc *info)
{
	return info->base_addr == 0 && info->limit == 0 &&
	       info->contents == 0 && info->read_exec_only == 0 &&
	       info->seg_32bit == 0 && info->limit_in_pages == 0 &&
	       info->seg_not_present == 0 && info->useable == 0;
}

/* a descriptor from a struct user_desc (x86's fill_ldt: DPL 3, accessed; never 64-bit code) */
static inline u64 wasm_fill_ldt(const struct user_desc *info)
{
	u64 base = info->base_addr, limit = info->limit;
	u64 type = (info->read_exec_only ^ 1) << 1 | info->contents << 2 | 1;

	return (limit & 0xffff) | (base & 0xffffff) << 16 | type << 40 |
	       1ULL << 44 | 3ULL << 45 | (u64)(info->seg_not_present ^ 1) << 47 |
	       ((limit >> 16) & 0xf) << 48 | (u64)info->useable << 52 |
	       (u64)info->seg_32bit << 54 |
	       (u64)info->limit_in_pages << 55 | (base >> 24) << 56;
}

/* and back (x86's fill_user_desc) */
static inline void wasm_fill_user_desc(struct user_desc *info, int idx, u64 d)
{
	memset(info, 0, sizeof(*info));
	info->entry_number = idx;
	info->base_addr = wasm_desc_base(d);
	info->limit = wasm_desc_limit(d);
	info->seg_32bit = (d >> 54) & 1;
	info->contents = (d >> 42) & 3;
	info->read_exec_only = !((d >> 41) & 1);
	info->limit_in_pages = (d >> 55) & 1;
	info->seg_not_present = !((d >> 47) & 1);
	info->useable = (d >> 52) & 1;
}

#endif
