// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's system calls: the table (arch/x86/entry/syscalls/syscall_64.tbl,
 * made into asm/syscall_table_64.h), the call from the user registers (as
 * arch/x86/entry/syscall_64.c's do_syscall_64 for a 64-bit program), and the
 * system calls x86-64 has of its own (arch/x86/kernel/sys_x86_64.c,
 * process_64.c, process.c).
 */
#include <linux/entry-common.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/sched.h>
#include <linux/syscalls.h>
#include <asm/prctl.h>
#include <asm/syscall.h>

SYSCALL_DEFINE0(ni_syscall)
{
	return sys_ni_syscall();
}

#define __SYSCALL(nr, sym) extern long __x64_##sym(const struct pt_regs *);
#define __SYSCALL_NORETURN(nr, sym) __SYSCALL(nr, sym)
#include <asm/syscall_table_64.h>
#undef __SYSCALL

#define __SYSCALL(nr, sym) case nr: return __x64_##sym(regs);
static long x64_sys_call(const struct pt_regs *regs, unsigned int nr)
{
	switch (nr) {
#include <asm/syscall_table_64.h>
	default: return __x64_sys_ni_syscall(regs);
	}
}
#undef __SYSCALL
#undef __SYSCALL_NORETURN

/*
 * A system call of the task's program, which the engine left at its syscall
 * instruction (rax the number, rcx and r11 already the instruction's: the
 * return address and the flags), and back to user mode.
 */
void wasm_isa_syscall(struct pt_regs *regs)
{
	long nr = regs->ax;

	regs->orig_ax = nr;
	regs->ax = -ENOSYS;
	if (likely(syscall_enter_from_user_mode_randomize_stack(regs, &nr))) {
		/*
		 * (an unsigned compare, as x86's; -1, a tracer's skip, keeps
		 * what rax has)
		 */
		if (likely((unsigned long)nr < NR_syscalls))
			regs->ax = x64_sys_call(regs, array_index_nospec(nr, NR_syscalls));
		else if (nr != -1L)
			regs->ax = -ENOSYS;
	}
	syscall_exit_to_user_mode(regs);
}

/* the offset in bytes, as x86-64's mmap takes it */
SYSCALL_DEFINE6(mmap, unsigned long, addr, unsigned long, len,
		unsigned long, prot, unsigned long, flags,
		unsigned long, fd, unsigned long, off)
{
	if (off & ~PAGE_MASK)
		return -EINVAL;
	return ksys_mmap_pgoff(addr, len, prot, flags, fd, off >> PAGE_SHIFT);
}

/*
 * The bases of FS and GS (do_arch_prctl_64), which the engine takes with the
 * task's registers. CPUID is always allowed: there is no CPUID faulting.
 */
SYSCALL_DEFINE2(arch_prctl, int, option, unsigned long, arg2)
{
	struct wasm_isa_thread *t = &current->thread.isa;

	switch (option) {
	case ARCH_SET_GS:
	case ARCH_SET_FS:
		if (unlikely(arg2 >= TASK_SIZE_MAX))
			return -EPERM;
		if (option == ARCH_SET_FS)
			t->fs_base = arg2;
		else
			t->gs_base = arg2;
		return 0;
	case ARCH_GET_FS:
		return put_user(t->fs_base, (unsigned long __user *)arg2);
	case ARCH_GET_GS:
		return put_user(t->gs_base, (unsigned long __user *)arg2);
	case ARCH_GET_CPUID:
		return 1;
	case ARCH_SET_CPUID:
		return -ENODEV;
	default:
		return -EINVAL;
	}
}

/*
 * No I/O ports: devices are calls to the devices' module, not ports. As x86
 * without CONFIG_X86_IOPL_IOPERM (arch/x86/kernel/ioport.c).
 */
SYSCALL_DEFINE3(ioperm, unsigned long, from, unsigned long, num, int, turn_on)
{
	return -ENOSYS;
}

SYSCALL_DEFINE1(iopl, unsigned int, level)
{
	return -ENOSYS;
}
