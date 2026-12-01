/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The ELF programs of RISC-V, RV64 (arch/riscv/include/asm/elf.h, without
 * 32-bit programs). No vDSO: glibc and musl make system calls instead; the
 * code a signal handler returns through is a page of the kernel's
 * (kernel/signal.c: arch_setup_additional_pages).
 */
#ifndef _ASM_WASM_RISCV64_ELF_H
#define _ASM_WASM_RISCV64_ELF_H

#include <uapi/linux/elf.h>
#include <asm/ptrace.h>
#include <asm/processor.h>

/* (riscv's uapi elf.h's, which a program's headers have) */
typedef unsigned long elf_greg_t;
typedef struct user_regs_struct elf_gregset_t;
#define ELF_NGREG	(sizeof(elf_gregset_t) / sizeof(elf_greg_t))
typedef union __riscv_fp_state elf_fpregset_t;

#define ELF_CLASS	ELFCLASS64
#define ELF_DATA	ELFDATA2LSB
#define ELF_ARCH	EM_RISCV
#define elf_check_arch(x)	((x)->e_machine == EM_RISCV && (x)->e_ident[EI_CLASS] == ELF_CLASS)
#define ELF_EXEC_PAGESIZE	4096
#define ELF_ET_DYN_BASE		(2 * TASK_SIZE / 3)
/* (as riscv's: none) */
#define ELF_PLATFORM		(NULL)

/* the processor's single-letter extensions as riscv's COMPAT_HWCAP_ISA_* (kernel/cpuinfo.c) */
extern unsigned int wasm_elf_hwcap;
#define ELF_HWCAP		(wasm_elf_hwcap)
#define ELF_HWCAP2		(0)

/* (as riscv's: a0 is the function to register with atexit, none) */
#define ELF_PLAT_INIT(_r, load_addr)	(_r)->a0 = 0

#define SET_PERSONALITY(ex)						\
do {									\
	current->personality &= ~READ_IMPLIES_EXEC;			\
} while (0)

/* a core dump's registers: user_regs_struct. (Its uses add no semicolon: linux/elfcore.h.) */
#define ELF_CORE_COPY_REGS(dest, regs)					\
	*(struct user_regs_struct *)&(dest) = (regs)->user_regs;

/* how much of a stack a signal frame needs at most (kernel/signal.c) */
unsigned long wasm_sigframe_size(void);
#define ARCH_DLINFO	NEW_AUX_ENT(AT_MINSIGSTKSZ, wasm_sigframe_size())

/* the page of the signal return (kernel/signal.c) */
#define ARCH_HAS_SETUP_ADDITIONAL_PAGES
struct linux_binprm;
int arch_setup_additional_pages(struct linux_binprm *bprm, int uses_interp);

#endif
