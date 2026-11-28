// SPDX-License-Identifier: GPL-2.0-only
/*
 * 32-bit x86 programs on x86-64's (IA32_EMULATION), as a 64-bit x86 kernel
 * runs them: their system calls through int 0x80 (x86's syscall_32.tbl, as
 * arch/x86/entry/syscall_32.c's do_int80_syscall_32), the system calls x86
 * has for them (arch/x86/kernel/sys_ia32.c), their TLS in the GDT
 * (set_thread_area: arch/x86/kernel/tls.c; the GDT itself is engine.c's),
 * their signal frames (arch/x86/kernel/signal_32.c, with the FPU's state as
 * the fsave header and FXSAVE's image: arch/x86/kernel/fpu/regset.c's
 * conversions), and their ELF programs' start.
 */
#include <linux/compat.h>
#include <linux/entry-common.h>
#include <linux/fadvise.h>
#include <linux/fs.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/personality.h>
#include <linux/ptrace.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/sched/task_stack.h>
#include <linux/signal.h>
#include <linux/stat.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>
#include <linux/unaligned.h>
#include <uapi/asm/sigcontext.h>
#include <asm/compat.h>
#include <asm/desc.h>
#include <asm/syscall.h>
#include <asm/unistd_32_ia32.h>

/* (the frame's FXSAVE image follows the fsave header: X86_FXSR_MAGIC) */
#define WASM_FXSR_MAGIC		0x0000
/* RFLAGS's bits a signal handler's return may set (x86's FIX_EFLAGS) */
#define X86_FLAGS_CF	0x0001UL
#define X86_FLAGS_PF	0x0004UL
#define X86_FLAGS_AF	0x0010UL
#define X86_FLAGS_ZF	0x0040UL
#define X86_FLAGS_SF	0x0080UL
#define X86_FLAGS_TF	0x0100UL
#define X86_FLAGS_IF	0x0200UL
#define X86_FLAGS_DF	0x0400UL
#define X86_FLAGS_OF	0x0800UL
#define X86_FLAGS_RF	0x10000UL
#define X86_FLAGS_AC	0x40000UL
#define FIX_EFLAGS	(X86_FLAGS_AC | X86_FLAGS_OF | X86_FLAGS_DF | X86_FLAGS_TF | \
			 X86_FLAGS_SF | X86_FLAGS_ZF | X86_FLAGS_AF | X86_FLAGS_PF | \
			 X86_FLAGS_CF | X86_FLAGS_RF)

/* ---- the system calls ---- */

#define __SYSCALL_WITH_COMPAT(nr, native, compat)	__SYSCALL(nr, compat)
#define __SYSCALL(nr, sym) extern long __ia32_##sym(const struct pt_regs *);
#define __SYSCALL_NORETURN(nr, sym) __SYSCALL(nr, sym)
#include <asm/syscall_table_ia32.h>
#undef __SYSCALL

#define __SYSCALL(nr, sym) case nr: return __ia32_##sym(regs);
static long ia32_sys_call(const struct pt_regs *regs, unsigned int nr)
{
	switch (nr) {
#include <asm/syscall_table_ia32.h>
	default: return __ia32_sys_ni_syscall(regs);
	}
}
#undef __SYSCALL
#undef __SYSCALL_NORETURN
#undef __SYSCALL_WITH_COMPAT


/*
 * A 32-bit program's system call (int 0x80, which the engine left the
 * program after): eax the number, ebx, ecx, edx, esi, edi and ebp the
 * arguments, eax the result; TS_COMPAT says it until the program runs again.
 */
void wasm_isa_ia32_syscall(struct pt_regs *regs)
{
	long nr = (int)regs->ax;

	current_thread_info()->status |= TS_COMPAT;
	regs->orig_ax = nr;
	regs->ax = -ENOSYS;
	if (likely(syscall_enter_from_user_mode_randomize_stack(regs, &nr))) {
		if (likely((unsigned long)nr < IA32_NR_syscalls))
			regs->ax = ia32_sys_call(regs, array_index_nospec(nr, IA32_NR_syscalls));
		else if (nr != -1L)
			regs->ax = -ENOSYS;
	}
	syscall_exit_to_user_mode(regs);
}

/* (x86's sys_ia32.c: 64-bit arguments in two registers, and the old structures) */
#define AA(__x)		((unsigned long)(__x))

SYSCALL_DEFINE3(ia32_truncate64, const char __user *, filename,
		unsigned long, offset_low, unsigned long, offset_high)
{
	return ksys_truncate(filename,
			    ((loff_t) offset_high << 32) | offset_low);
}

SYSCALL_DEFINE3(ia32_ftruncate64, unsigned int, fd,
		unsigned long, offset_low, unsigned long, offset_high)
{
	return ksys_ftruncate(fd, ((loff_t) offset_high << 32) | offset_low,
			FTRUNCATE_LFS);
}

/* warning: next two assume little endian */
SYSCALL_DEFINE5(ia32_pread64, unsigned int, fd, char __user *, ubuf,
		u32, count, u32, poslo, u32, poshi)
{
	return ksys_pread64(fd, ubuf, count,
			    ((loff_t)AA(poshi) << 32) | AA(poslo));
}

SYSCALL_DEFINE5(ia32_pwrite64, unsigned int, fd, const char __user *, ubuf,
		u32, count, u32, poslo, u32, poshi)
{
	return ksys_pwrite64(fd, ubuf, count,
			     ((loff_t)AA(poshi) << 32) | AA(poslo));
}


/*
 * Some system calls that need sign extended arguments. This could be
 * done by a generic wrapper.
 */
SYSCALL_DEFINE6(ia32_fadvise64_64, int, fd, __u32, offset_low,
		__u32, offset_high, __u32, len_low, __u32, len_high,
		int, advice)
{
	return ksys_fadvise64_64(fd,
				 (((u64)offset_high)<<32) | offset_low,
				 (((u64)len_high)<<32) | len_low,
				 advice);
}

SYSCALL_DEFINE4(ia32_readahead, int, fd, unsigned int, off_lo,
		unsigned int, off_hi, size_t, count)
{
	return ksys_readahead(fd, ((u64)off_hi << 32) | off_lo, count);
}

SYSCALL_DEFINE6(ia32_sync_file_range, int, fd, unsigned int, off_low,
		unsigned int, off_hi, unsigned int, n_low,
		unsigned int, n_hi, int, flags)
{
	return ksys_sync_file_range(fd,
				    ((u64)off_hi << 32) | off_low,
				    ((u64)n_hi << 32) | n_low, flags);
}

SYSCALL_DEFINE5(ia32_fadvise64, int, fd, unsigned int, offset_lo,
		unsigned int, offset_hi, size_t, len, int, advice)
{
	return ksys_fadvise64_64(fd, ((u64)offset_hi << 32) | offset_lo,
				 len, advice);
}

SYSCALL_DEFINE6(ia32_fallocate, int, fd, int, mode,
		unsigned int, offset_lo, unsigned int, offset_hi,
		unsigned int, len_lo, unsigned int, len_hi)
{
	return ksys_fallocate(fd, mode, ((u64)offset_hi << 32) | offset_lo,
			      ((u64)len_hi << 32) | len_lo);
}

#ifdef CONFIG_IA32_EMULATION
/*
 * Another set for IA32/LFS -- x86_64 struct stat is different due to

/* (glibc's struct stat64 of i386: x86's asm/ia32.h) */
struct stat64 {
	unsigned long long	st_dev;
	unsigned char		__pad0[4];
	unsigned int		__st_ino;
	unsigned int		st_mode;
	unsigned int		st_nlink;
	unsigned int		st_uid;
	unsigned int		st_gid;
	unsigned long long	st_rdev;
	unsigned char		__pad3[4];
	long long		st_size;
	unsigned int		st_blksize;
	long long		st_blocks;
	unsigned		st_atime;
	unsigned		st_atime_nsec;
	unsigned		st_mtime;
	unsigned		st_mtime_nsec;
	unsigned		st_ctime;
	unsigned		st_ctime_nsec;
	unsigned long long	st_ino;
} __attribute__((packed));

static int cp_stat64(struct stat64 __user *ubuf, struct kstat *stat)
{
	typeof(ubuf->st_uid) uid = 0;
	typeof(ubuf->st_gid) gid = 0;
	SET_UID(uid, from_kuid_munged(current_user_ns(), stat->uid));
	SET_GID(gid, from_kgid_munged(current_user_ns(), stat->gid));
	if (!user_write_access_begin(ubuf, sizeof(struct stat64)))
		return -EFAULT;
	unsafe_put_user(huge_encode_dev(stat->dev), &ubuf->st_dev, Efault);
	unsafe_put_user(stat->ino, &ubuf->__st_ino, Efault);
	unsafe_put_user(stat->ino, &ubuf->st_ino, Efault);
	unsafe_put_user(stat->mode, &ubuf->st_mode, Efault);
	unsafe_put_user(stat->nlink, &ubuf->st_nlink, Efault);
	unsafe_put_user(uid, &ubuf->st_uid, Efault);
	unsafe_put_user(gid, &ubuf->st_gid, Efault);
	unsafe_put_user(huge_encode_dev(stat->rdev), &ubuf->st_rdev, Efault);
	unsafe_put_user(stat->size, &ubuf->st_size, Efault);
	unsafe_put_user(stat->atime.tv_sec, &ubuf->st_atime, Efault);
	unsafe_put_user(stat->atime.tv_nsec, &ubuf->st_atime_nsec, Efault);
	unsafe_put_user(stat->mtime.tv_sec, &ubuf->st_mtime, Efault);
	unsafe_put_user(stat->mtime.tv_nsec, &ubuf->st_mtime_nsec, Efault);
	unsafe_put_user(stat->ctime.tv_sec, &ubuf->st_ctime, Efault);
	unsafe_put_user(stat->ctime.tv_nsec, &ubuf->st_ctime_nsec, Efault);
	unsafe_put_user(stat->blksize, &ubuf->st_blksize, Efault);
	unsafe_put_user(stat->blocks, &ubuf->st_blocks, Efault);
	user_access_end();
	return 0;
Efault:
	user_write_access_end();
	return -EFAULT;
}

COMPAT_SYSCALL_DEFINE2(ia32_stat64, const char __user *, filename,
		       struct stat64 __user *, statbuf)
{
	struct kstat stat;
	int ret = vfs_stat(filename, &stat);

	if (!ret)
		ret = cp_stat64(statbuf, &stat);
	return ret;
}

COMPAT_SYSCALL_DEFINE2(ia32_lstat64, const char __user *, filename,
		       struct stat64 __user *, statbuf)
{
	struct kstat stat;
	int ret = vfs_lstat(filename, &stat);
	if (!ret)
		ret = cp_stat64(statbuf, &stat);
	return ret;
}

COMPAT_SYSCALL_DEFINE2(ia32_fstat64, unsigned int, fd,
		       struct stat64 __user *, statbuf)
{
	struct kstat stat;
	int ret = vfs_fstat(fd, &stat);
	if (!ret)
		ret = cp_stat64(statbuf, &stat);
	return ret;
}

COMPAT_SYSCALL_DEFINE4(ia32_fstatat64, unsigned int, dfd,
		       const char __user *, filename,
		       struct stat64 __user *, statbuf, int, flag)
{
	struct kstat stat;
	int error;

	error = vfs_fstatat(dfd, filename, &stat, flag);
	if (error)
		return error;
	return cp_stat64(statbuf, &stat);
}

/*
 * Linux/i386 didn't use to be able to handle more than
 * 4 system call parameters, so these system calls used a memory
 * block for parameter passing..
 */

struct mmap_arg_struct32 {
	unsigned int addr;
	unsigned int len;
	unsigned int prot;
	unsigned int flags;
	unsigned int fd;
	unsigned int offset;
};

COMPAT_SYSCALL_DEFINE1(ia32_mmap, struct mmap_arg_struct32 __user *, arg)
{
	struct mmap_arg_struct32 a;

	if (copy_from_user(&a, arg, sizeof(a)))
		return -EFAULT;

	if (a.offset & ~PAGE_MASK)
		return -EINVAL;

	return ksys_mmap_pgoff(a.addr, a.len, a.prot, a.flags, a.fd,
			       a.offset>>PAGE_SHIFT);
}

/*
 * The 32-bit clone ABI is CONFIG_CLONE_BACKWARDS
 */
COMPAT_SYSCALL_DEFINE5(ia32_clone, unsigned long, clone_flags,
		       unsigned long, newsp, int __user *, parent_tidptr,
		       unsigned long, tls_val, int __user *, child_tidptr)
{
	struct kernel_clone_args args = {
		.flags		= (clone_flags & ~CSIGNAL),
		.pidfd		= parent_tidptr,
		.child_tid	= child_tidptr,
		.parent_tid	= parent_tidptr,
		.exit_signal	= (clone_flags & CSIGNAL),
		.stack		= newsp,
		.tls		= tls_val,
	};

	return kernel_clone(&args);
}
#endif /* CONFIG_IA32_EMULATION */

/* ---- the TLS: GDT entries 12 to 14 (x86's tls.c) ---- */

static bool tls_desc_okay(const struct user_desc *info)
{
	if (wasm_ldt_empty(info) || wasm_ldt_zero(info))
		return true;
	/* (no 16-bit segments, data segments only, present) */
	return info->seg_32bit && info->contents <= 1 && !info->seg_not_present;
}

static int get_free_idx(void)
{
	int idx;

	for (idx = 0; idx < GDT_ENTRY_TLS_ENTRIES; idx++)
		if (!current->thread.isa.tls_array[idx])
			return idx + GDT_ENTRY_TLS_MIN;
	return -ESRCH;
}

/*
 * Set entry `idx` of task `p`'s TLS from the user_desc at `u_info`. (The
 * engine finds the segments of FS and GS that point to it again before the
 * task next runs: engine.c.)
 */
int wasm_ia32_set_tls(struct task_struct *p, int idx,
		      struct user_desc __user *u_info, int can_allocate)
{
	struct user_desc info;

	if (copy_from_user(&info, u_info, sizeof(info)))
		return -EFAULT;
	if (!tls_desc_okay(&info))
		return -EINVAL;
	if (idx == -1)
		idx = info.entry_number;
	if (idx == -1 && can_allocate) {
		idx = get_free_idx();
		if (idx < 0)
			return idx;
		if (put_user(idx, &u_info->entry_number))
			return -EFAULT;
	}
	if (idx < GDT_ENTRY_TLS_MIN || idx > GDT_ENTRY_TLS_MAX)
		return -EINVAL;
	p->thread.isa.tls_array[idx - GDT_ENTRY_TLS_MIN] =
		wasm_ldt_empty(&info) || wasm_ldt_zero(&info) ? 0 : wasm_fill_ldt(&info);
	return 0;
}

SYSCALL_DEFINE1(set_thread_area, struct user_desc __user *, u_info)
{
	return wasm_ia32_set_tls(current, -1, u_info, 1);
}

SYSCALL_DEFINE1(get_thread_area, struct user_desc __user *, u_info)
{
	struct user_desc info;
	int idx;

	if (get_user(idx, &u_info->entry_number))
		return -EFAULT;
	if (idx < GDT_ENTRY_TLS_MIN || idx > GDT_ENTRY_TLS_MAX)
		return -EINVAL;
	idx = array_index_nospec(idx - GDT_ENTRY_TLS_MIN, GDT_ENTRY_TLS_ENTRIES);
	wasm_fill_user_desc(&info, idx + GDT_ENTRY_TLS_MIN,
			    current->thread.isa.tls_array[idx]);
	if (copy_to_user(u_info, &info, sizeof(info)))
		return -EFAULT;
	return 0;
}

/* ---- the FPU's state in a 32-bit frame (x86's fpu/regset.c) ---- */

/* the FPU as after FNINIT (engine.c) */
void wasm_isa_fpu_init(struct task_struct *t);
void wasm_fpu_sync(struct task_struct *t);
void wasm_fpu_changed(struct task_struct *t);

/* the fsave header of struct _fpstate_32 (x86's struct user_i387_ia32_struct) */
struct wasm_i387_ia32 {
	u32 cwd, swd, twd, fip, fcs, foo, fos;
	u32 st_space[20];
};

static inline unsigned short twd_i387_to_fxsr(unsigned short twd)
{
	unsigned int tmp;

	/* Transform each pair of bits into 01 (valid) or 00 (empty) */
	tmp = ~twd;
	tmp = (tmp | (tmp >> 1)) & 0x5555; /* 0V0V0V0V0V0V0V0V */
	/* and move the valid bits to the lower byte. */
	tmp = (tmp | (tmp >> 1)) & 0x3333; /* 00VV00VV00VV00VV */
	tmp = (tmp | (tmp >> 2)) & 0x0f0f; /* 0000VVVV0000VVVV */
	tmp = (tmp | (tmp >> 4)) & 0x00ff; /* 00000000VVVVVVVV */
	return tmp;
}

#define FPREG_ADDR(f, n)	((void *)&(f)[32] + (n)*16)
#define FP_EXP_TAG_VALID	0
#define FP_EXP_TAG_ZERO		1
#define FP_EXP_TAG_SPECIAL	2
#define FP_EXP_TAG_EMPTY	3

static u32 twd_fxsr_to_i387(const u8 *fx)
{
	u32 tos = (get_unaligned_le16(fx + 2) >> 11) & 7;
	u32 twd = (unsigned long) fx[4];
	u32 tag, ret = 0xffff0000u;
	int i;

	for (i = 0; i < 8; i++, twd >>= 1) {
		if (twd & 0x1) {
			const u8 *st = FPREG_ADDR(fx, (i - tos) & 7);
			u16 exponent = get_unaligned_le16(st + 8) & 0x7fff;
			u64 significand = get_unaligned_le64(st);

			switch (exponent) {
			case 0x7fff:
				tag = FP_EXP_TAG_SPECIAL;
				break;
			case 0x0000:
				tag = significand ? FP_EXP_TAG_SPECIAL : FP_EXP_TAG_ZERO;
				break;
			default:
				tag = (significand >> 63) ? FP_EXP_TAG_VALID :
							    FP_EXP_TAG_SPECIAL;
				break;
			}
		} else {
			tag = FP_EXP_TAG_EMPTY;
		}
		ret |= tag << (2 * i);
	}
	return ret;
}

static void convert_from_fxsr(struct wasm_i387_ia32 *env, struct task_struct *t)
{
	const u8 *fx = t->thread.isa.fxsave;
	int i;

	env->cwd = get_unaligned_le16(fx) | 0xffff0000u;
	env->swd = get_unaligned_le16(fx + 2) | 0xffff0000u;
	env->twd = twd_fxsr_to_i387(fx);
	env->fip = get_unaligned_le32(fx + 8);
	env->foo = get_unaligned_le32(fx + 16);
	/* (the segments at the exception: what 64-bit FXSAVE does not keep) */
	env->fcs = task_pt_regs(t)->cs;
	env->fos = t->thread.isa.ds | 0xffff0000u;
	for (i = 0; i < 8; ++i)
		memcpy((u8 *)env->st_space + i * 10, FPREG_ADDR(fx, i), 10);
}

static void convert_to_fxsr(u8 *fx, const struct wasm_i387_ia32 *env)
{
	int i;

	put_unaligned_le16(env->cwd, fx);
	put_unaligned_le16(env->swd, fx + 2);
	fx[4] = twd_i387_to_fxsr(env->twd);
	put_unaligned_le16((u16)(env->fcs >> 16), fx + 6);
	put_unaligned_le64(env->fip, fx + 8);
	put_unaligned_le64(env->foo, fx + 16);
	for (i = 0; i < 8; ++i)
		memcpy(FPREG_ADDR(fx, i), (u8 *)env->st_space + i * 10, 10);
}

/* the task's FPU into a frame's struct _fpstate_32 (fsave's header, then FXSAVE's image) */
static bool ia32_save_fpstate(struct _fpstate_32 __user *buf)
{
	struct wasm_i387_ia32 env;
	u16 sw;

	wasm_fpu_sync(current);
	sw = get_unaligned_le16(current->thread.isa.fxsave + 2);
	convert_from_fxsr(&env, current);
	if (copy_to_user(buf, &env, sizeof(env)) ||
	    put_user(sw, &buf->status) ||
	    put_user(WASM_FXSR_MAGIC, &buf->magic) ||
	    copy_to_user(&buf->_fxsr_env[0], current->thread.isa.fxsave, 512))
		return false;
	return true;
}

static bool ia32_restore_fpstate(struct _fpstate_32 __user *buf)
{
	struct wasm_i387_ia32 env;
	u8 fx[512];

	if (!buf) {
		wasm_isa_fpu_init(current);
		return true;
	}
	if (copy_from_user(fx, &buf->_fxsr_env[0], sizeof(fx)) ||
	    copy_from_user(&env, buf, sizeof(env)))
		return false;
	/* (reserved MXCSR bits are FXRSTOR's #GP: a bad frame) */
	if (get_unaligned_le32(fx + 24) & ~0xffffU)
		return false;
	/* the x87's registers from the fsave header, which the handler may have changed */
	convert_to_fxsr(fx, &env);
	memcpy(current->thread.isa.fxsave, fx, sizeof(fx));
	wasm_fpu_changed(current);
	return true;
}

/* ---- the signal frames (x86's signal_32.c) ---- */

struct ucontext_ia32 {
	unsigned int	  uc_flags;
	unsigned int	  uc_link;
	compat_stack_t	  uc_stack;
	struct sigcontext_32 uc_mcontext;
	compat_sigset_t	  uc_sigmask;	/* mask last for extensibility */
};

struct sigframe_ia32 {
	u32 pretcode;
	int sig;
	struct sigcontext_32 sc;
	/* (unused: the FPU's state is after retcode[], as x86's) */
	struct _fpstate_32 fpstate_unused;
	unsigned int extramask[1];
	char retcode[8];
};

struct rt_sigframe_ia32 {
	u32 pretcode;
	int sig;
	u32 pinfo;
	u32 puc;
	compat_siginfo_t info;
	struct ucontext_ia32 uc;
	char retcode[8];
};

static inline u16 fixup_rpl(u16 sel)
{
	return sel <= 3 ? sel : sel | 3;
}

/* the frame's place below the stack, the FPU's state 64-byte aligned above it */
static void __user *ia32_get_sigframe(struct ksignal *ksig, struct pt_regs *regs,
				      size_t frame_size, void __user **fpstate)
{
	unsigned long sp = regs->sp & 0xffffffffUL;

	sp = sigsp(sp, ksig);
	sp = round_down(sp - sizeof(struct _fpstate_32), 64);
	*fpstate = (void __user *)sp;
	sp -= frame_size;
	/* (the handler's stack is 16-byte aligned after its return address, as i386's ABI says) */
	sp = ((sp + 4) & -16UL) - 4;
	return (void __user *)sp;
}

/* how much of a stack a 32-bit signal frame needs at most (AT_MINSIGSTKSZ) */
unsigned long wasm_ia32_sigframe_size(void)
{
	return sizeof(struct rt_sigframe_ia32) + sizeof(struct _fpstate_32) + 64 + 16;
}

static int ia32_setup_sigcontext(struct sigcontext_32 __user *sc,
				 void __user *fpstate, struct pt_regs *regs,
				 unsigned int mask)
{
	struct wasm_isa_thread *t = &current->thread.isa;

	if (!ia32_save_fpstate(fpstate))
		return -EFAULT;
	if (put_user(t->gsindex, (unsigned int __user *)&sc->gs) ||
	    put_user(t->fsindex, (unsigned int __user *)&sc->fs) ||
	    put_user(t->ds, (unsigned int __user *)&sc->ds) ||
	    put_user(t->es, (unsigned int __user *)&sc->es) ||
	    put_user(regs->di, &sc->di) || put_user(regs->si, &sc->si) ||
	    put_user(regs->bp, &sc->bp) || put_user(regs->sp, &sc->sp) ||
	    put_user(regs->bx, &sc->bx) || put_user(regs->dx, &sc->dx) ||
	    put_user(regs->cx, &sc->cx) || put_user(regs->ax, &sc->ax) ||
	    put_user(t->trap_nr, &sc->trapno) ||
	    put_user(t->error_code, &sc->err) ||
	    put_user(regs->ip, &sc->ip) ||
	    put_user(regs->cs, (unsigned int __user *)&sc->cs) ||
	    put_user(regs->flags, &sc->flags) ||
	    put_user(regs->sp, &sc->sp_at_signal) ||
	    put_user(regs->ss, (unsigned int __user *)&sc->ss) ||
	    put_user(ptr_to_compat(fpstate), &sc->fpstate) ||
	    put_user(mask, &sc->oldmask) ||
	    put_user(t->cr2, &sc->cr2))
		return -EFAULT;
	return 0;
}

/* the handler's registers: its data segments flat, ax the signal, -mregparm=3's dx and cx */
static void ia32_enter_handler(struct ksignal *ksig, struct pt_regs *regs,
			       void __user *frame, unsigned long dx,
			       unsigned long cx)
{
	regs->sp = (unsigned long)frame;
	regs->ip = (unsigned long)ksig->ka.sa.sa_handler;
	regs->ax = ksig->sig;
	regs->dx = dx;
	regs->cx = cx;
	current->thread.isa.ds = __USER_DS;
	current->thread.isa.es = __USER_DS;
	regs->cs = __USER32_CS;
	regs->ss = __USER_DS;
}

int wasm_ia32_setup_frame(struct ksignal *ksig, struct pt_regs *regs)
{
	compat_sigset_t *set = (compat_sigset_t *)sigmask_to_save();
	struct sigframe_ia32 __user *frame;
	void __user *restorer, *fp;
	/* (popl %eax; movl $__NR_ia32_sigreturn, %eax; int $0x80) */
	static const struct {
		u16 poplmovl;
		u32 val;
		u16 int80;
	} __attribute__((packed)) code = { 0xb858, __NR_ia32_sigreturn, 0x80cd };

	frame = ia32_get_sigframe(ksig, regs, sizeof(*frame), &fp);
	restorer = ksig->ka.sa.sa_flags & SA_RESTORER ?
		   ksig->ka.sa.sa_restorer : (void __user *)&frame->retcode;
	if (!access_ok(frame, sizeof(*frame)) ||
	    put_user(ksig->sig, &frame->sig) ||
	    ia32_setup_sigcontext(&frame->sc, fp, regs, set->sig[0]) ||
	    put_user(set->sig[1], &frame->extramask[0]) ||
	    put_user(ptr_to_compat(restorer), &frame->pretcode) ||
	    copy_to_user(frame->retcode, &code, sizeof(code)))
		return -EFAULT;
	ia32_enter_handler(ksig, regs, frame, 0, 0);
	return 0;
}

int wasm_ia32_setup_rt_frame(struct ksignal *ksig, struct pt_regs *regs)
{
	compat_sigset_t *set = (compat_sigset_t *)sigmask_to_save();
	struct rt_sigframe_ia32 __user *frame;
	void __user *restorer, *fp;
	/* (movl $__NR_ia32_rt_sigreturn, %eax; int $0x80) */
	static const struct {
		u8 movl;
		u32 val;
		u16 int80;
		u8 pad;
	} __attribute__((packed)) code = { 0xb8, __NR_ia32_rt_sigreturn, 0x80cd, 0 };

	frame = ia32_get_sigframe(ksig, regs, sizeof(*frame), &fp);
	/* (no vDSO: the frame's own code returns, as x86's when it has none) */
	restorer = ksig->ka.sa.sa_flags & SA_RESTORER ?
		   ksig->ka.sa.sa_restorer : (void __user *)&frame->retcode;
	if (!access_ok(frame, sizeof(*frame)) ||
	    put_user(ksig->sig, &frame->sig) ||
	    put_user(ptr_to_compat(&frame->info), &frame->pinfo) ||
	    put_user(ptr_to_compat(&frame->uc), &frame->puc) ||
	    put_user(0, &frame->uc.uc_flags) ||
	    put_user(0, &frame->uc.uc_link) ||
	    __compat_save_altstack(&frame->uc.uc_stack, regs->sp) ||
	    put_user(ptr_to_compat(restorer), &frame->pretcode) ||
	    copy_to_user(frame->retcode, &code, sizeof(code)) ||
	    ia32_setup_sigcontext(&frame->uc.uc_mcontext, fp, regs, set->sig[0]) ||
	    copy_to_user(&frame->uc.uc_sigmask, set, sizeof(*set)) ||
	    copy_siginfo_to_user32(&frame->info, &ksig->info))
		return -EFAULT;
	ia32_enter_handler(ksig, regs, frame, (unsigned long)&frame->info,
			   (unsigned long)&frame->uc);
	return 0;
}

static bool ia32_restore_sigcontext(struct pt_regs *regs,
				    struct sigcontext_32 __user *usc)
{
	struct wasm_isa_thread *t = &current->thread.isa;
	struct sigcontext_32 sc;

	/* (a restarted system call's restart block is not kept: -EINTR) */
	current->restart_block.fn = do_no_restart_syscall;
	if (copy_from_user(&sc, usc, sizeof(sc)))
		return false;
	regs->bx = sc.bx;
	regs->cx = sc.cx;
	regs->dx = sc.dx;
	regs->si = sc.si;
	regs->di = sc.di;
	regs->bp = sc.bp;
	regs->ax = sc.ax;
	regs->sp = sc.sp;
	regs->ip = sc.ip;
	/* (user mode: CPL 3) */
	regs->cs = sc.cs | 0x03;
	regs->ss = sc.ss | 0x03;
	regs->flags = (regs->flags & ~FIX_EFLAGS) | (sc.flags & FIX_EFLAGS);
	regs->orig_ax = -1;
	t->gsindex = fixup_rpl(sc.gs);
	t->fsindex = fixup_rpl(sc.fs);
	t->ds = fixup_rpl(sc.ds);
	t->es = fixup_rpl(sc.es);
	return ia32_restore_fpstate(compat_ptr(sc.fpstate));
}

SYSCALL32_DEFINE0(sigreturn)
{
	struct pt_regs *regs = current_pt_regs();
	struct sigframe_ia32 __user *frame = (struct sigframe_ia32 __user *)(regs->sp - 8);
	sigset_t set;

	if (!access_ok(frame, sizeof(*frame)))
		goto badframe;
	if (__get_user(set.sig[0], &frame->sc.oldmask) ||
	    __get_user(((__u32 *)&set)[1], &frame->extramask[0]))
		goto badframe;
	set_current_blocked(&set);
	if (!ia32_restore_sigcontext(regs, &frame->sc))
		goto badframe;
	return regs->ax;
badframe:
	force_sig(SIGSEGV);
	return 0;
}

SYSCALL32_DEFINE0(rt_sigreturn)
{
	struct pt_regs *regs = current_pt_regs();
	struct rt_sigframe_ia32 __user *frame = (struct rt_sigframe_ia32 __user *)(regs->sp - 4);
	sigset_t set;

	if (!access_ok(frame, sizeof(*frame)))
		goto badframe;
	if (__get_user(*(__u64 *)&set, (__u64 __user *)&frame->uc.uc_sigmask))
		goto badframe;
	set_current_blocked(&set);
	if (!ia32_restore_sigcontext(regs, &frame->uc.uc_mcontext))
		goto badframe;
	if (compat_restore_altstack(&frame->uc.uc_stack))
		goto badframe;
	return regs->ax;
badframe:
	force_sig(SIGSEGV);
	return 0;
}

/* a handler set by a 32-bit program's sigaction gets 32-bit frames (as x86's) */
void sigaction_compat_abi(struct k_sigaction *act, struct k_sigaction *oact)
{
	if (!act)
		return;
	act->sa.sa_flags &= ~SA_IA32_ABI;
	if (in_ia32_syscall())
		act->sa.sa_flags |= SA_IA32_ABI;
}

/* ---- the start of a 32-bit ELF program, and its personality ---- */

void wasm_ia32_start_thread(struct pt_regs *regs, u32 new_ip, u32 new_sp)
{
	struct wasm_isa_thread *t = &current->thread.isa;

	t->fsindex = 0;
	t->gsindex = 0;
	t->fs_base = 0;
	t->gs_base = 0;
	t->ds = __USER_DS;
	t->es = __USER_DS;
	regs->ip = new_ip;
	regs->sp = new_sp;
	regs->cs = __USER32_CS;
	regs->ss = __USER_DS;
	regs->flags = X86_FLAGS_IF;
}

void wasm_ia32_set_personality(void)
{
	/* (its address space ends at 4 GiB; its exec is a 32-bit system call from now) */
	set_thread_flag(TIF_ADDR32);
	current_thread_info()->status |= TS_COMPAT;
}

/* ---- ptrace by a 32-bit tracer: the generic requests ---- */

long compat_arch_ptrace(struct task_struct *child, compat_long_t request,
			compat_ulong_t caddr, compat_ulong_t cdata)
{
	return compat_ptrace_request(child, request, caddr, cdata);
}
