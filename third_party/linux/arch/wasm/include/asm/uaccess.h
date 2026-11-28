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

#include <asm-generic/uaccess.h>

#endif
