/* SPDX-License-Identifier: GPL-2.0-only */
/* The machine's answers to the engine's questions (kernel/machine.c), as the engine calls them. */
#ifndef _ASM_WASM_RISCV64_MACHINE_ISA_H
#define _ASM_WASM_RISCV64_MACHINE_ISA_H

#include <linux/types.h>

u64 tm_m_mmio_read(u64 addr, u32 size);
void tm_m_mmio_write(u64 addr, u32 size, u64 value);
u32 tm_m_csr_read(u32 csr);
u32 tm_m_csr_write(u32 csr, u64 value);
u32 tm_m_sbi(void);
u64 tm_m_interrupts(void);
void tm_m_enabled(u64 sie);

#endif
