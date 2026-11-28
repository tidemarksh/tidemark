/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Futexes: the word in user memory, reached through the task's page tables
 * (mm/uaccess.c), changed with wasm's atomics, as the programs on the engine
 * change it on any CPU.
 */
#ifndef _ASM_WASM_FUTEX_H
#define _ASM_WASM_FUTEX_H

#include <linux/futex.h>
#include <linux/uaccess.h>
#include <asm/errno.h>

static inline int arch_futex_atomic_op_inuser(int op, u32 oparg, int *oval,
					      u32 __user *uaddr)
{
	u32 *p = wasm_user_word(uaddr);

	if (!p)
		return -EFAULT;
	switch (op) {
	case FUTEX_OP_SET:
		*oval = __atomic_exchange_n(p, oparg, __ATOMIC_SEQ_CST);
		return 0;
	case FUTEX_OP_ADD:
		*oval = __atomic_fetch_add(p, oparg, __ATOMIC_SEQ_CST);
		return 0;
	case FUTEX_OP_OR:
		*oval = __atomic_fetch_or(p, oparg, __ATOMIC_SEQ_CST);
		return 0;
	case FUTEX_OP_ANDN:
		*oval = __atomic_fetch_and(p, ~oparg, __ATOMIC_SEQ_CST);
		return 0;
	case FUTEX_OP_XOR:
		*oval = __atomic_fetch_xor(p, oparg, __ATOMIC_SEQ_CST);
		return 0;
	default:
		return -ENOSYS;
	}
}

static inline int futex_atomic_cmpxchg_inatomic(u32 *uval, u32 __user *uaddr,
						u32 oldval, u32 newval)
{
	u32 *p = wasm_user_word(uaddr);
	u32 seen = oldval;

	if (!p)
		return -EFAULT;
	__atomic_compare_exchange_n(p, &seen, newval, false, __ATOMIC_SEQ_CST,
				    __ATOMIC_SEQ_CST);
	*uval = seen;
	return 0;
}

#endif
