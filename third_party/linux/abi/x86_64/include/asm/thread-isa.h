/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_X86_64_THREAD_ISA_H
#define _ASM_WASM_X86_64_THREAD_ISA_H

/*
 * The bases of FS and GS (arch_prctl, the TLS of clone), and the last
 * exception's vector, error code and (for a page fault) address, which a
 * signal's frame tells the program (struct sigcontext's trapno, err, cr2), as
 * x86's thread_struct keeps them.
 */
/*
 * And the task's whole processor state as the engine has it (its state bytes:
 * the registers the kernel keeps in pt_regs are put in at each entry to user
 * mode; the rest, the FPU's and SSE's, is the program's own), which the engine
 * ran it in last.
 */
#define WASM_ISA_STATE_BYTES	1024

struct wasm_isa_thread {
	unsigned long fs_base;
	unsigned long gs_base;
	unsigned long trap_nr;
	unsigned long error_code;
	unsigned long cr2;
	unsigned char state[WASM_ISA_STATE_BYTES];
};

#endif
