/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The types of 32-bit x86 programs' system calls (arch/x86/include/asm/compat.h,
 * without x32), and whether a system call is one (thread_info's TS_COMPAT,
 * kernel/ia32.c).
 */
#ifndef _ASM_WASM_X86_64_COMPAT_ISA_H
#define _ASM_WASM_X86_64_COMPAT_ISA_H

#include <linux/types.h>
#include <linux/sched.h>
#include <linux/sched/task_stack.h>
#include <asm/processor.h>
#include <asm/user32.h>
#include <asm/unistd.h>

#define compat_mode_t	compat_mode_t
typedef u16		compat_mode_t;

#define __compat_uid_t	__compat_uid_t
typedef u16		__compat_uid_t;
typedef u16		__compat_gid_t;

#define compat_dev_t	compat_dev_t
typedef u16		compat_dev_t;

#define compat_ipc_pid_t compat_ipc_pid_t
typedef u16		 compat_ipc_pid_t;

#define compat_statfs	compat_statfs

#include <asm-generic/compat.h>

#define COMPAT_UTS_MACHINE	"i686\0\0"

typedef u16		compat_nlink_t;

struct compat_stat {
	u32		st_dev;
	compat_ino_t	st_ino;
	compat_mode_t	st_mode;
	compat_nlink_t	st_nlink;
	__compat_uid_t	st_uid;
	__compat_gid_t	st_gid;
	u32		st_rdev;
	u32		st_size;
	u32		st_blksize;
	u32		st_blocks;
	u32		st_atime;
	u32		st_atime_nsec;
	u32		st_mtime;
	u32		st_mtime_nsec;
	u32		st_ctime;
	u32		st_ctime_nsec;
	u32		__unused4;
	u32		__unused5;
};

/* IA32 aligns 64-bit quantities to 4 bytes: compat flock64 is packed */
#define __ARCH_NEED_COMPAT_FLOCK64_PACKED

struct compat_statfs {
	int		f_type;
	int		f_bsize;
	int		f_blocks;
	int		f_bfree;
	int		f_bavail;
	int		f_files;
	int		f_ffree;
	compat_fsid_t	f_fsid;
	int		f_namelen;	/* SunOS ignores this field. */
	int		f_frsize;
	int		f_flags;
	int		f_spare[4];
};

/* in a 32-bit program's system call (int 0x80: kernel/ia32.c) */
#define TS_COMPAT	0x0002

static inline bool in_ia32_syscall(void)
{
	return current_thread_info()->status & TS_COMPAT;
}

static inline bool in_32bit_syscall(void)
{
	return in_ia32_syscall();
}

static inline bool in_compat_syscall(void)
{
	return in_ia32_syscall();
}
#define in_compat_syscall in_compat_syscall	/* override the generic impl */
#define compat_need_64bit_alignment_fixup in_ia32_syscall

#endif
