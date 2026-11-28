/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_FAULT_H
#define _ASM_WASM_FAULT_H

#include <asm/ptrace.h>

/* what a user access that faulted was (mm/fault.c) */
#define WASM_FAULT_WRITE	(1U << 0)
#define WASM_FAULT_EXEC		(1U << 1)
/* the page was there: its protection refused the access */
#define WASM_FAULT_PRESENT	(1U << 2)

void wasm_user_fault(struct pt_regs *regs, unsigned long addr,
		     unsigned int access);
/* what the instruction set's signal frame tells of the fault (its sigcontext) */
void wasm_isa_fault_info(unsigned long addr, unsigned int access);

#endif
