// SPDX-License-Identifier: GPL-2.0-only
/*
 * RISC-V's system calls: the table (the generic one with riscv's ABIs, made
 * into asm/syscall_table_64.h), the call from the user registers (as
 * arch/riscv/kernel/traps.c's do_trap_ecall_u, on the generic entry), and
 * the system calls riscv has of its own (arch/riscv/kernel/sys_riscv.c,
 * sys_hwprobe.c).
 */
#include <linux/entry-common.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/sched.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>
#include <asm/hwprobe.h>
#include <asm/syscall.h>

SYSCALL_DEFINE0(ni_syscall)
{
	return sys_ni_syscall();
}

/* the offset in bytes, as riscv's mmap takes it */
SYSCALL_DEFINE6(mmap, unsigned long, addr, unsigned long, len,
		unsigned long, prot, unsigned long, flags,
		unsigned long, fd, unsigned long, off)
{
	if (offset_in_page(off) != 0)
		return -EINVAL;
	return ksys_mmap_pgoff(addr, len, prot, flags, fd, off >> PAGE_SHIFT);
}

/* (the engine finds written code by itself: nothing to flush, as on a processor whose caches are coherent) */
SYSCALL_DEFINE3(riscv_flush_icache, uintptr_t, start, uintptr_t, end,
		uintptr_t, flags)
{
	return flags & ~1UL ? -EINVAL : 0;
}

/* what every CPU has (kernel/cpuinfo.c says it so too) */
static u64 wasm_hwprobe_value(s64 key)
{
	switch (key) {
	case RISCV_HWPROBE_KEY_MVENDORID:
	case RISCV_HWPROBE_KEY_MARCHID:
	case RISCV_HWPROBE_KEY_MIMPID:
		return 0;
	case RISCV_HWPROBE_KEY_BASE_BEHAVIOR:
		return RISCV_HWPROBE_BASE_BEHAVIOR_IMA;
	case RISCV_HWPROBE_KEY_IMA_EXT_0:
		return RISCV_HWPROBE_IMA_FD | RISCV_HWPROBE_IMA_C |
		       RISCV_HWPROBE_EXT_ZBA | RISCV_HWPROBE_EXT_ZBB |
		       RISCV_HWPROBE_EXT_ZBS | RISCV_HWPROBE_EXT_ZICBOZ |
		       RISCV_HWPROBE_EXT_ZBC | RISCV_HWPROBE_EXT_ZFH |
		       RISCV_HWPROBE_EXT_ZFHMIN | RISCV_HWPROBE_EXT_ZIHINTNTL |
		       RISCV_HWPROBE_EXT_ZFA | RISCV_HWPROBE_EXT_ZACAS |
		       RISCV_HWPROBE_EXT_ZICOND | RISCV_HWPROBE_EXT_ZIHINTPAUSE |
		       RISCV_HWPROBE_EXT_ZIMOP | RISCV_HWPROBE_EXT_ZCA |
		       RISCV_HWPROBE_EXT_ZCB | RISCV_HWPROBE_EXT_ZCD |
		       RISCV_HWPROBE_EXT_ZCMOP | RISCV_HWPROBE_EXT_ZAWRS |
		       RISCV_HWPROBE_EXT_ZICNTR | RISCV_HWPROBE_EXT_ZICBOM |
		       RISCV_HWPROBE_EXT_ZAAMO | RISCV_HWPROBE_EXT_ZALRSC |
		       RISCV_HWPROBE_EXT_ZABHA;
	/* (a misaligned access is an access like another to the engine) */
	case RISCV_HWPROBE_KEY_CPUPERF_0:
	case RISCV_HWPROBE_KEY_MISALIGNED_SCALAR_PERF:
		return RISCV_HWPROBE_MISALIGNED_SCALAR_FAST;
	case RISCV_HWPROBE_KEY_MISALIGNED_VECTOR_PERF:
		return RISCV_HWPROBE_MISALIGNED_VECTOR_UNSUPPORTED;
	case RISCV_HWPROBE_KEY_ZICBOZ_BLOCK_SIZE:
	case RISCV_HWPROBE_KEY_ZICBOM_BLOCK_SIZE:
		return 64;
	case RISCV_HWPROBE_KEY_HIGHEST_VIRT_ADDRESS:
		return TASK_SIZE - 1;
	case RISCV_HWPROBE_KEY_TIME_CSR_FREQ:
		return 10000000;
	case RISCV_HWPROBE_KEY_IMA_EXT_1:
		return RISCV_HWPROBE_EXT_ZICCLSM | RISCV_HWPROBE_EXT_ZICCAMOA |
		       RISCV_HWPROBE_EXT_ZICCIF | RISCV_HWPROBE_EXT_ZICCRSE |
		       RISCV_HWPROBE_EXT_ZA64RS;
	default:
		return 0;
	}
}

static bool wasm_hwprobe_known(s64 key)
{
	return (key >= RISCV_HWPROBE_KEY_MVENDORID &&
		key <= RISCV_HWPROBE_KEY_MISALIGNED_VECTOR_PERF &&
		key != RISCV_HWPROBE_KEY_VENDOR_EXT_THEAD_0) ||
	       key == RISCV_HWPROBE_KEY_ZICBOM_BLOCK_SIZE ||
	       key == RISCV_HWPROBE_KEY_IMA_EXT_1;
}

/* riscv_hwprobe: every CPU alike (as riscv's do_riscv_hwprobe; WHICH_CPUS: every set CPU matches or none) */
SYSCALL_DEFINE5(riscv_hwprobe, struct riscv_hwprobe __user *, pairs,
		size_t, pair_count, size_t, cpusetsize, unsigned long __user *,
		cpus, unsigned int, flags)
{
	size_t k;

	if (flags & ~RISCV_HWPROBE_WHICH_CPUS)
		return -EINVAL;
	if (flags & RISCV_HWPROBE_WHICH_CPUS) {
		/* (a CPU matches if every pair's value is the CPU's: else the set is cleared) */
		for (k = 0; k < pair_count; k++) {
			struct riscv_hwprobe p;

			if (copy_from_user(&p, &pairs[k], sizeof(p)))
				return -EFAULT;
			if (!wasm_hwprobe_known(p.key) || wasm_hwprobe_value(p.key) != p.value)
				return clear_user(cpus, cpusetsize) ? -EFAULT : 0;
		}
		return 0;
	}
	for (k = 0; k < pair_count; k++) {
		struct riscv_hwprobe p;

		if (get_user(p.key, &pairs[k].key))
			return -EFAULT;
		if (wasm_hwprobe_known(p.key)) {
			p.value = wasm_hwprobe_value(p.key);
		} else {
			p.key = -1;
			p.value = 0;
		}
		if (copy_to_user(&pairs[k], &p, sizeof(p)))
			return -EFAULT;
	}
	return 0;
}

/* (the generic table names compat entry points too: no 32-bit programs, the native one) */
#define __SYSCALL_WITH_COMPAT(nr, native, compat)	__SYSCALL(nr, native)
#define __SYSCALL(nr, sym) extern long __riscv_##sym(const struct pt_regs *);
#define __SYSCALL_NORETURN(nr, sym) __SYSCALL(nr, sym)
#include <asm/syscall_table_64.h>
#undef __SYSCALL

#define __SYSCALL(nr, sym) case nr: return __riscv_##sym(regs);
static long riscv_sys_call(const struct pt_regs *regs, unsigned int nr)
{
	switch (nr) {
#include <asm/syscall_table_64.h>
	default: return __riscv_sys_ni_syscall(regs);
	}
}
#undef __SYSCALL
#undef __SYSCALL_NORETURN
#undef __SYSCALL_WITH_COMPAT

/*
 * A system call of the task's program, which the engine left at its ECALL (PC
 * the ECALL, as sepc): past it, a7 the number, a0..a5 the arguments, a0 the
 * result, and back to user mode.
 */
void wasm_isa_syscall(struct pt_regs *regs)
{
	long nr = regs->a7;

	regs->epc += 4;
	regs->orig_a0 = regs->a0;
	regs->syscallno = nr;
	if (likely(syscall_enter_from_user_mode_randomize_stack(regs, &nr))) {
		/* (an unsigned compare; -1, a tracer's skip, keeps what a0 has) */
		if (likely((unsigned long)nr < NR_syscalls))
			regs->a0 = riscv_sys_call(regs, array_index_nospec(nr, NR_syscalls));
		else if (nr != -1L)
			regs->a0 = -ENOSYS;
	}
	syscall_exit_to_user_mode(regs);
}
