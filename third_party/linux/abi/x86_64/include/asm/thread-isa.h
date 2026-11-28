/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_X86_64_THREAD_ISA_H
#define _ASM_WASM_X86_64_THREAD_ISA_H

/*
 * The bases of FS and GS (arch_prctl, the TLS of clone), and the last
 * exception's vector, error code and (for a page fault) address, which a
 * signal's frame tells the program (struct sigcontext's trapno, err, cr2), as
 * x86's thread_struct keeps them.
 */
struct wasm_isa_thread {
	unsigned long fs_base;
	unsigned long gs_base;
	unsigned long trap_nr;
	unsigned long error_code;
	unsigned long cr2;
};

#endif
