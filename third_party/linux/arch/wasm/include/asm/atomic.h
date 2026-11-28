/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Atomic counters on shared memory: wasm's atomic loads, stores and
 * read-modify-write instructions, through clang's __atomic builtins. The
 * other operations are made of these by linux/atomic/atomic-arch-fallback.h.
 */
#ifndef _ASM_WASM_ATOMIC_H
#define _ASM_WASM_ATOMIC_H

#include <linux/types.h>
#include <asm/cmpxchg.h>

#define ATOMIC64_INIT(i)	{ (i) }

#define WASM_ATOMIC_OPS(pfx, type)					\
static __always_inline type arch_##pfx##_read(const pfx##_t *v)		\
{									\
	return __atomic_load_n(&v->counter, __ATOMIC_RELAXED);		\
}									\
static __always_inline void arch_##pfx##_set(pfx##_t *v, type i)	\
{									\
	__atomic_store_n(&v->counter, i, __ATOMIC_RELAXED);		\
}									\
WASM_ATOMIC_OP(pfx, type, add)						\
WASM_ATOMIC_OP(pfx, type, sub)						\
WASM_ATOMIC_OP_RETURN(pfx, type, add)					\
WASM_ATOMIC_OP_RETURN(pfx, type, sub)					\
WASM_ATOMIC_OP(pfx, type, and)						\
WASM_ATOMIC_OP(pfx, type, or)						\
WASM_ATOMIC_OP(pfx, type, xor)						\
static __always_inline type arch_##pfx##_xchg(pfx##_t *v, type n)	\
{									\
	return arch_xchg(&v->counter, n);				\
}									\
static __always_inline type arch_##pfx##_cmpxchg(pfx##_t *v, type o, type n) \
{									\
	return arch_cmpxchg(&v->counter, o, n);				\
}

#define WASM_ATOMIC_OP(pfx, type, op)					\
static __always_inline void arch_##pfx##_##op(type i, pfx##_t *v)	\
{									\
	__atomic_fetch_##op(&v->counter, i, __ATOMIC_SEQ_CST);		\
}									\
static __always_inline type arch_##pfx##_fetch_##op(type i, pfx##_t *v)\
{									\
	return __atomic_fetch_##op(&v->counter, i, __ATOMIC_SEQ_CST);	\
}

#define WASM_ATOMIC_OP_RETURN(pfx, type, op)				\
static __always_inline type arch_##pfx##_##op##_return(type i, pfx##_t *v)\
{									\
	return __atomic_##op##_fetch(&v->counter, i, __ATOMIC_SEQ_CST);	\
}

WASM_ATOMIC_OPS(atomic, int)
WASM_ATOMIC_OPS(atomic64, s64)

#define arch_atomic_add arch_atomic_add
#define arch_atomic_sub arch_atomic_sub
#define arch_atomic_and arch_atomic_and
#define arch_atomic_or arch_atomic_or
#define arch_atomic_xor arch_atomic_xor
#define arch_atomic_fetch_add arch_atomic_fetch_add
#define arch_atomic_fetch_sub arch_atomic_fetch_sub
#define arch_atomic_fetch_and arch_atomic_fetch_and
#define arch_atomic_fetch_or arch_atomic_fetch_or
#define arch_atomic_fetch_xor arch_atomic_fetch_xor
#define arch_atomic_xchg arch_atomic_xchg
#define arch_atomic_add_return arch_atomic_add_return
#define arch_atomic_sub_return arch_atomic_sub_return
#define arch_atomic_cmpxchg arch_atomic_cmpxchg
#define arch_atomic64_add arch_atomic64_add
#define arch_atomic64_sub arch_atomic64_sub
#define arch_atomic64_and arch_atomic64_and
#define arch_atomic64_or arch_atomic64_or
#define arch_atomic64_xor arch_atomic64_xor
#define arch_atomic64_fetch_add arch_atomic64_fetch_add
#define arch_atomic64_fetch_sub arch_atomic64_fetch_sub
#define arch_atomic64_fetch_and arch_atomic64_fetch_and
#define arch_atomic64_fetch_or arch_atomic64_fetch_or
#define arch_atomic64_fetch_xor arch_atomic64_fetch_xor
#define arch_atomic64_xchg arch_atomic64_xchg
#define arch_atomic64_add_return arch_atomic64_add_return
#define arch_atomic64_sub_return arch_atomic64_sub_return
#define arch_atomic64_cmpxchg arch_atomic64_cmpxchg

#undef WASM_ATOMIC_OP
#undef WASM_ATOMIC_OP_RETURN
#undef WASM_ATOMIC_OPS

#endif
