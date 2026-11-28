/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The CPUs are workers on one shared memory: an ordering of plain accesses
 * across them is wasm's atomic.fence (sequentially consistent: the only one).
 */
#ifndef _ASM_WASM_BARRIER_H
#define _ASM_WASM_BARRIER_H

#define mb()	__atomic_thread_fence(__ATOMIC_SEQ_CST)
#define rmb()	mb()
#define wmb()	mb()

#include <asm-generic/barrier.h>

#endif
