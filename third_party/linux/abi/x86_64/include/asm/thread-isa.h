/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_X86_64_THREAD_ISA_H
#define _ASM_WASM_X86_64_THREAD_ISA_H

#include <linux/types.h>

/*
 * A task's registers other than its pt_regs: the bases of FS and GS
 * (arch_prctl, the TLS of clone), the FPU's and SSE's state as FXSAVE writes
 * it, and the data segments' selectors, the second of the two blocks the
 * engine runs a program on in place (tm_cpu_x86_64::user::regs: FS's base at
 * 0, GS's at 8, FXSAVE's image at 16, the selectors at 528). Then the last exception's vector, error code and (for a page
 * fault) address, which a signal's frame tells the program (struct
 * sigcontext's trapno, err, cr2), as x86's thread_struct keeps them.
 */
struct wasm_isa_thread {
	unsigned long fs_base;
	unsigned long gs_base;
	u8 fxsave[512] __aligned(16);
	/* the selectors of DS, ES, FS and GS (the engine's block: at 528) */
	u16 ds, es, fsindex, gsindex;
	/* a 32-bit program's TLS: GDT entries 12 to 14 (set_thread_area: kernel/ia32.c) */
	u64 tls_array[3];
	unsigned long trap_nr;
	unsigned long error_code;
	unsigned long cr2;
} __aligned(16);

#endif
