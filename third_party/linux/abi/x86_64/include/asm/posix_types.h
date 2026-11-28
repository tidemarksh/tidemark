/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* The kernel takes x86-64's types, as arch/x86 does for a 64-bit kernel. */
#ifdef __KERNEL__
#include <asm/posix_types_64.h>
#else
#include_next <asm/posix_types.h>
#endif
