/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A task's registers other than its pt_regs: TPIDR_EL0 and TPIDRRO_EL0 (the
 * TLS), and the FPU's and SIMD's state (FPSR, FPCR, V0..V31), the second of
 * the two blocks the engine runs a program on in place
 * (tm_cpu_aarch64::user::regs: TPIDR at 0, TPIDRRO at 8, FPSR at 16, FPCR at
 * 20, the V registers at 32). The FPU's state stays in the engine between runs
 * of the same task, as arm64 leaves it in the CPU: kernel/engine.c's
 * wasm_fpu_sync and wasm_fpu_changed. Then what the last exception said, for
 * the signal it raises (arm64's thread.fault_address and fault_code).
 */
#ifndef _ASM_WASM_AARCH64_THREAD_ISA_H
#define _ASM_WASM_AARCH64_THREAD_ISA_H

#include <linux/types.h>

struct wasm_isa_thread {
	unsigned long tpidr;
	unsigned long tpidrro;
	u32 fpsr;
	u32 fpcr;
	u64 __pad;
	__uint128_t vregs[32];
	/* the kernel wrote the FPU's state: the program gets it at its next run */
	bool fpu_changed;
	/* the last exception's syndrome (ESR_EL1), and what a fault's signal says */
	unsigned long esr;
	unsigned long fault_address;
	unsigned long fault_code;
};

#endif
