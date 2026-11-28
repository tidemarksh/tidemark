/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * Signals as x86-64's Linux has them: for the kernel, what
 * arch/x86/include/asm/signal.h adds for a 64-bit kernel to x86's uapi
 * asm/signal.h (the set of 64 signals, the restorer of sigaction).
 */
#ifndef _ASM_WASM_X86_64_SIGNAL_H
#define _ASM_WASM_X86_64_SIGNAL_H

#ifdef __KERNEL__
#ifndef __ASSEMBLER__

#define _NSIG		64
#define _NSIG_BPW	64
#define _NSIG_WORDS	(_NSIG / _NSIG_BPW)

typedef unsigned long old_sigset_t;

typedef struct {
	unsigned long sig[_NSIG_WORDS];
} sigset_t;

#define SA_IA32_ABI	0x02000000u
#define SA_X32_ABI	0x01000000u

#endif /* !__ASSEMBLER__ */

#include_next <asm/signal.h>

#ifndef __ASSEMBLER__
#define __ARCH_HAS_SA_RESTORER
#include <asm/sigcontext.h>
#endif

#else
#include_next <asm/signal.h>
#endif

#endif
