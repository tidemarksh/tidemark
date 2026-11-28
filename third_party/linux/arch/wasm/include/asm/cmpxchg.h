/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Exchanges on shared memory: wasm's atomic read-modify-write instructions
 * (sequentially consistent, every size from 1 to 8 bytes), through clang's
 * __atomic builtins.
 */
#ifndef _ASM_WASM_CMPXCHG_H
#define _ASM_WASM_CMPXCHG_H

#define arch_xchg(ptr, v)						\
	__atomic_exchange_n((ptr), (v), __ATOMIC_SEQ_CST)

#define arch_cmpxchg(ptr, old, new)					\
({									\
	__typeof__(*(ptr)) __old = (old);				\
	__atomic_compare_exchange_n((ptr), &__old, (new), false,	\
				    __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);\
	__old;								\
})

#define arch_cmpxchg_local(ptr, old, new)	arch_cmpxchg((ptr), (old), (new))
#define arch_cmpxchg64(ptr, old, new)		arch_cmpxchg((ptr), (old), (new))
#define arch_cmpxchg64_local(ptr, old, new)	arch_cmpxchg((ptr), (old), (new))

#endif
