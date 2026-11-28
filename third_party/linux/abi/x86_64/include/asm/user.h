/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * x86-64's user registers as ptrace and core dumps give them, in the layout of
 * x86's own (arch/x86/include/asm/user_64.h).
 */
#ifndef _ASM_WASM_X86_64_USER_H
#define _ASM_WASM_X86_64_USER_H

#include <linux/types.h>

/* FXSAVE's image */
struct user_i387_struct {
	unsigned short	cwd;
	unsigned short	swd;
	unsigned short	twd;	/* the tag word in FXSAVE's abridged form */
	unsigned short	fop;
	__u64	rip;
	__u64	rdp;
	__u32	mxcsr;
	__u32	mxcsr_mask;
	__u32	st_space[32];	/* 8 registers of 16 bytes */
	__u32	xmm_space[64];	/* 16 registers of 16 bytes */
	__u32	padding[24];
};

struct user_regs_struct {
	unsigned long	r15;
	unsigned long	r14;
	unsigned long	r13;
	unsigned long	r12;
	unsigned long	bp;
	unsigned long	bx;
	unsigned long	r11;
	unsigned long	r10;
	unsigned long	r9;
	unsigned long	r8;
	unsigned long	ax;
	unsigned long	cx;
	unsigned long	dx;
	unsigned long	si;
	unsigned long	di;
	unsigned long	orig_ax;
	unsigned long	ip;
	unsigned long	cs;
	unsigned long	flags;
	unsigned long	sp;
	unsigned long	ss;
	unsigned long	fs_base;
	unsigned long	gs_base;
	unsigned long	ds;
	unsigned long	es;
	unsigned long	fs;
	unsigned long	gs;
};

#endif
