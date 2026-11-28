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

#define SET_PERSONALITY(ex)						\
do {									\
	clear_thread_flag(TIF_ADDR32);					\
	current_thread_info()->status &= ~0x0002;			\
	set_personality(PER_LINUX);					\
} while (0)

#ifdef CONFIG_IA32_EMULATION
/*
 * 32-bit programs (kernel/ia32.c, as x86's asm/elf.h): their start, their
 * address space (TIF_ADDR32), no vDSO. A core dump's registers have the
 * 64-bit layout (without regsets, the compat core dump shares its type).
 */
#define compat_elf_check_arch(x)					\
	((x)->e_machine == EM_386 || (x)->e_machine == EM_486)
void wasm_ia32_start_thread(struct pt_regs *regs, u32 new_ip, u32 new_sp);
#define COMPAT_START_THREAD(ex, regs, new_ip, new_sp)			\
	wasm_ia32_start_thread(regs, new_ip, new_sp)
void wasm_ia32_set_personality(void);
#define COMPAT_SET_PERSONALITY(ex)	wasm_ia32_set_personality()
#define COMPAT_ELF_PLATFORM	("i686")
#define COMPAT_ELF_HWCAP	(wasm_elf_hwcap)
#define COMPAT_ELF_ET_DYN_BASE	(TASK_UNMAPPED_BASE + 0x1000000)
unsigned long wasm_ia32_sigframe_size(void);
#define COMPAT_ARCH_DLINFO	NEW_AUX_ENT(AT_MINSIGSTKSZ, wasm_ia32_sigframe_size())
typedef elf_gregset_t compat_elf_gregset_t;
#define compat_elf_gregset_t	compat_elf_gregset_t
#endif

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
