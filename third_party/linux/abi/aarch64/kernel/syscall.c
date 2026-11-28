// SPDX-License-Identifier: GPL-2.0-only
/*
 * AArch64's system calls: the table (the generic one with arm64's ABIs, made
 * into asm/syscall_table_64.h), the call from the user registers (as
 * arch/arm64/kernel/syscall.c's el0_svc_common, on the generic entry), and the
 * system calls arm64 has of its own (arch/arm64/kernel/sys.c).
 */
#include <linux/entry-common.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/personality.h>
#include <linux/sched.h>
#include <linux/syscalls.h>
#include <asm/syscall.h>

SYSCALL_DEFINE0(ni_syscall)
{
	return sys_ni_syscall();
}

/* the offset in bytes, as arm64's mmap takes it */
SYSCALL_DEFINE6(mmap, unsigned long, addr, unsigned long, len,
		unsigned long, prot, unsigned long, flags,
		unsigned long, fd, unsigned long, off)
{
	if (offset_in_page(off) != 0)
		return -EINVAL;
	return ksys_mmap_pgoff(addr, len, prot, flags, fd, off >> PAGE_SHIFT);
}

/* (no 32-bit programs: their personality is not one this kernel has, as arm64's without them) */
SYSCALL_DEFINE1(arm64_personality, unsigned int, personality)
{
	if (personality(personality) == PER_LINUX32)
		return -EINVAL;
	return ksys_personality(personality);
}
#define __arm64_sys_personality __arm64_sys_arm64_personality

/* (the generic table names compat entry points too: no 32-bit programs, the native one) */
#define __SYSCALL_WITH_COMPAT(nr, native, compat)	__SYSCALL(nr, native)
#define __SYSCALL(nr, sym) extern long __arm64_##sym(const struct pt_regs *);
#define __SYSCALL_NORETURN(nr, sym) __SYSCALL(nr, sym)
#include <asm/syscall_table_64.h>
#undef __SYSCALL

#define __SYSCALL(nr, sym) case nr: return __arm64_##sym(regs);
static long arm64_sys_call(const struct pt_regs *regs, unsigned int nr)
{
	switch (nr) {
#include <asm/syscall_table_64.h>
	default: return __arm64_sys_ni_syscall(regs);
	}
}
#undef __SYSCALL
#undef __SYSCALL_NORETURN
#undef __SYSCALL_WITH_COMPAT

/*
 * A system call of the task's program, which the engine left after its SVC
 * (PC the next instruction): x8 the number, x0..x5 the arguments, x0 the
 * result, and back to user mode.
 */
void wasm_isa_syscall(struct pt_regs *regs)
{
	long nr = regs->regs[8];

	regs->orig_x0 = regs->regs[0];
	regs->syscallno = nr;
	if (likely(syscall_enter_from_user_mode_randomize_stack(regs, &nr))) {
		/* (an unsigned compare; -1, a tracer's skip, keeps what x0 has) */
		if (likely((unsigned long)nr < NR_syscalls))
			regs->regs[0] = arm64_sys_call(regs, array_index_nospec(nr, NR_syscalls));
		else if (nr != -1L)
			regs->regs[0] = -ENOSYS;
	}
	syscall_exit_to_user_mode(regs);
}
