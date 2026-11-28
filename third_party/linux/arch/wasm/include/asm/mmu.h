/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What an address space has of the architecture's: the page whose code a
 * signal handler returns through, for an instruction set whose programs may
 * give none (AArch64's: arm64 has its vDSO's sigtramp; abi/aarch64's
 * kernel/signal.c maps a page of its own). Otherwise as asm-generic/mmu.h.
 */
#ifndef _ASM_WASM_MMU_H
#define _ASM_WASM_MMU_H

#ifndef __ASSEMBLER__
typedef struct {
	unsigned long		end_brk;
	void __user		*sigpage;
} mm_context_t;
#endif

#endif
