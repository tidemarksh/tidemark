/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_X86_64_THREAD_ISA_H
#define _ASM_WASM_X86_64_THREAD_ISA_H

/* the bases of FS and GS (arch_prctl, the TLS of clone) */
struct wasm_isa_thread {
	unsigned long fs_base;
	unsigned long gs_base;
};

#endif
