/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The ELF programs of x86-64 (arch/x86/include/asm/elf.h, the 64-bit case).
 * There is no vDSO: musl and glibc make system calls instead.
 */
#ifndef _ASM_WASM_X86_64_ELF_H
#define _ASM_WASM_X86_64_ELF_H

#include <uapi/linux/elf.h>
#include <asm/user.h>
#include <asm/processor.h>

typedef unsigned long elf_greg_t;
#define ELF_NGREG	(sizeof(struct user_regs_struct) / sizeof(elf_greg_t))
typedef elf_greg_t elf_gregset_t[ELF_NGREG];
typedef struct user_i387_struct elf_fpregset_t;

#define ELF_CLASS	ELFCLASS64
#define ELF_DATA	ELFDATA2LSB
#define ELF_ARCH	EM_X86_64

#define elf_check_arch(x)	((x)->e_machine == EM_X86_64)

#define ELF_EXEC_PAGESIZE	4096
#define ELF_ET_DYN_BASE		(TASK_SIZE / 3 * 2)

#define ELF_PLATFORM		("x86_64")
/* what CPUID's leaf 1 says in EDX: filled in from the processor the engine shows */
extern unsigned int wasm_elf_hwcap;
#define ELF_HWCAP		(wasm_elf_hwcap)

#define SET_PERSONALITY(ex)	set_personality(PER_LINUX)

/*
 * A core dump's registers: pt_regs is in user_regs_struct's order up to SS
 * (asm/user-regs.h); then the FS and GS bases; the data segments are 0 (64-bit
 * code has none of its own). (Its uses add no semicolon: linux/elfcore.h.)
 */
#define ELF_CORE_COPY_REGS(pr_reg, regs)				\
do {									\
	struct user_regs_struct *__u = (void *)&(pr_reg);		\
									\
	memcpy(__u, (regs), sizeof(struct pt_regs));			\
	__u->fs_base = current->thread.isa.fs_base;			\
	__u->gs_base = current->thread.isa.gs_base;			\
	__u->ds = __u->es = __u->fs = __u->gs = 0;			\
} while (0);

/* how much of a stack a signal frame needs at most (kernel/signal.c) */
unsigned long wasm_sigframe_size(void);
#define ARCH_DLINFO	NEW_AUX_ENT(AT_MINSIGSTKSZ, wasm_sigframe_size())

#endif
