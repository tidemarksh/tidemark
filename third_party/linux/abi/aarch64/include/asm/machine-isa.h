/* SPDX-License-Identifier: GPL-2.0-only */
/* The machine's answers to the engine's questions (kernel/machine.c), as the engine calls them. */
#ifndef _ASM_WASM_AARCH64_MACHINE_ISA_H
#define _ASM_WASM_AARCH64_MACHINE_ISA_H

#include <linux/types.h>

u64 tm_m_mmio_read(u64 addr, u32 size);
void tm_m_mmio_write(u64 addr, u32 size, u64 value);
u32 tm_m_sysreg_read(u32 reg);
u32 tm_m_sysreg_write(u32 reg, u64 value);
u32 tm_m_call(u32 kind, u32 imm);
u32 tm_m_irq_pending(void);
u32 tm_m_fiq_pending(void);

#endif
