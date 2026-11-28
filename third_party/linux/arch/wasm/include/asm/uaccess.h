/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The kernel reaches user memory by walking the task's page tables (in its
 * instruction set's format) to the physical page, which is a place in linear
 * memory (mm/uaccess.c). A page that is not there is faulted in as the
 * processor's access would fault it in, and the walk is made again.
 */
#ifndef _ASM_WASM_UACCESS_H
#define _ASM_WASM_UACCESS_H

#include <linux/types.h>

unsigned long raw_copy_from_user(void *to, const void __user *from,
				 unsigned long n);
unsigned long raw_copy_to_user(void __user *to, const void *from,
			       unsigned long n);
unsigned long __clear_user(void __user *to, unsigned long n);
#define __clear_user __clear_user
/* where the aligned u32 at a user address is in linear memory (faulted in for a write); NULL: it cannot be */
u32 *wasm_user_word(u32 __user *uaddr);

/*
 * The kernel's own memory is linear memory, at its physical addresses: read
 * and written as it is (copy_from_kernel_nofault_allowed keeps the addresses
 * inside the RAM, mm/uaccess.c, where nothing faults). Not through the user
 * page tables, which do not map it.
 */
#define arch_get_kernel_nofault(dst, src, type, err_label)		\
do {									\
	__builtin_memcpy((dst), (const void *)(src), sizeof(type));	\
	if (0)								\
		goto err_label;						\
} while (0)

#define arch_put_kernel_nofault(dst, src, type, err_label)		\
do {									\
	__builtin_memcpy((void *)(dst), (src), sizeof(type));		\
	if (0)								\
		goto err_label;						\
} while (0)

#include <asm-generic/uaccess.h>

#endif
