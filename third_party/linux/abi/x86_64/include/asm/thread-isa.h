/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_X86_64_THREAD_ISA_H
#define _ASM_WASM_X86_64_THREAD_ISA_H

#include <linux/types.h>

/*
 * A task's registers other than its pt_regs: the bases of FS and GS
 * (arch_prctl, the TLS of clone), the data segments' selectors, and the
 * FPU's and SSE's state as FXSAVE writes it, the second of the two blocks the
 * engine runs a program on in place (tm_cpu_x86_64::user::regs: FS's base at
 * 0, GS's at 8, the selectors at 16, FXSAVE's image at 32). The FPU's state
 * stays in the engine between runs of the same task, as Linux on x86 leaves
 * it in the CPU: it is written to fxsave when the task leaves the CPU or the
 * kernel reads it (wasm_fpu_sync), and loaded again when the kernel changed
 * it (wasm_fpu_changed) or another task ran. Then the last exception's vector, error code and (for a page
 * fault) address, which a signal's frame tells the program (struct
 * sigcontext's trapno, err, cr2), as x86's thread_struct keeps them.
 */
struct wasm_isa_thread {
	unsigned long fs_base;
	unsigned long gs_base;
	/* the selectors of DS, ES, FS and GS (the engine's block: at 16) */
	u16 ds, es, fsindex, gsindex;
	u8 fxsave[512] __aligned(16);
	/*
	 * fxsave is older than what the engine's processor of the task's CPU has
	 * (the task's program ran since it was loaded: kernel/engine.c's
	 * wasm_fpu_owner), or newer (the kernel wrote it: fpu_changed)
	 */
	bool fpu_changed;
	/* a 32-bit program's TLS: GDT entries 12 to 14 (set_thread_area: kernel/ia32.c) */
	u64 tls_array[3];
	unsigned long trap_nr;
	unsigned long error_code;
	unsigned long cr2;
} __aligned(16);

#endif
