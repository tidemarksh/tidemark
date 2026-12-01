/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A task's registers other than its pt_regs: the floating-point unit's
 * (f0..f31, fcsr) and the vector unit's (v0..v31, vstart, vl, vtype, vcsr),
 * which the engine runs a program on in place, with its pt_regs
 * (kernel/engine.c's wasm_places says where each is; the TLS is tp, x4, in
 * pt_regs). The units' state stays in the engine between runs of the same
 * task, as riscv leaves it in the CPU: kernel/engine.c's wasm_fpu_sync and
 * wasm_fpu_changed. (The vector unit is off for programs, sstatus.VS: its
 * registers are kept only because the engine gives them with the FPU's.)
 * Then what the last exception said, for the signal it raises.
 */
#ifndef _ASM_WASM_RISCV64_THREAD_ISA_H
#define _ASM_WASM_RISCV64_THREAD_ISA_H

#include <linux/types.h>

struct wasm_isa_thread {
	u64 f[32];
	u32 fcsr;
	__uint128_t vregs[32];
	u64 vstart;
	u64 vl;
	u64 vtype;
	u32 vcsr;
	/* the kernel wrote the units' state: the program gets it at its next run */
	bool fpu_changed;
	/* the last exception's cause (scause) and value (stval) */
	unsigned long cause;
	unsigned long badaddr;
};

#endif
