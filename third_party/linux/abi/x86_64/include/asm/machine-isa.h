/* SPDX-License-Identifier: GPL-2.0-only */
/* The machine's answers to the engine's questions (kernel/machine.c), as the engine calls them. */
#ifndef _ASM_WASM_X86_64_MACHINE_ISA_H
#define _ASM_WASM_X86_64_MACHINE_ISA_H

#include <linux/types.h>

u64 tm_m_mmio_read(u64 addr, u32 size);
void tm_m_mmio_write(u64 addr, u32 size, u64 value);
u32 tm_m_io_in(u32 port, u32 size);
void tm_m_io_out(u32 port, u32 size, u32 value);
u64 tm_m_tsc(void);
u32 tm_m_msr_read(u32 msr);
u32 tm_m_msr_write(u32 msr, u64 value);
u64 tm_m_cr8_read(void);
void tm_m_cr8_write(u64 value);
void tm_m_cpuid(u32 leaf, u32 subleaf);
u64 tm_m_random(void);
s32 tm_m_pending_interrupt(void);
void tm_m_acknowledge_interrupt(u32 vector);

#endif
