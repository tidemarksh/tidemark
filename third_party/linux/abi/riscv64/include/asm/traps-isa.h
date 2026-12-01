/* SPDX-License-Identifier: GPL-2.0-only */
/* RISC-V's exception codes (scause) a program meets (arch/riscv/include/asm/csr.h). */
#ifndef _ASM_WASM_RISCV64_TRAPS_ISA_H
#define _ASM_WASM_RISCV64_TRAPS_ISA_H

#define EXC_INST_MISALIGNED	0
#define EXC_INST_ACCESS		1
#define EXC_INST_ILLEGAL	2
#define EXC_BREAKPOINT		3
#define EXC_LOAD_MISALIGNED	4
#define EXC_LOAD_ACCESS		5
#define EXC_STORE_MISALIGNED	6
#define EXC_STORE_ACCESS	7
#define EXC_SYSCALL		8
#define EXC_INST_PAGE_FAULT	12
#define EXC_LOAD_PAGE_FAULT	13
#define EXC_STORE_PAGE_FAULT	15

#endif
