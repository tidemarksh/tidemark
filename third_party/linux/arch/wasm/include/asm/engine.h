/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The engine, which runs the user programs (the engine's wasm module: its
 * exports, which this module imports as "engine"; crates/engine/wasm), and
 * the place in the guest's memory the two share (tm_engine_api::shared: these
 * numbers are its public layout). The page made the engine before the kernel
 * started (packages/user), with the guest's RAM below the shared place.
 */
#ifndef _ASM_WASM_ENGINE_H
#define _ASM_WASM_ENGINE_H

#include <linux/types.h>

#define WASM_ENGINE(name) __attribute__((import_module("engine"), import_name(#name)))

/* this thread's processor `k`, in the state of `len` bytes at its shared place */
WASM_ENGINE(tm_vcpu_make) u32 tm_vcpu_make(u32 k, u32 len);
/* run it until it stops: TM_EXIT_* */
WASM_ENGINE(tm_vcpu_run) u32 tm_vcpu_run(void);
/* its state, as bytes at its shared place (their number); give it the state of `len` bytes there */
WASM_ENGINE(tm_vcpu_state) u32 tm_vcpu_state(void);
WASM_ENGINE(tm_vcpu_set_state) u32 tm_vcpu_set_state(u32 len);
/*
 * Only its registers: its mapping is the one it runs with, and what it
 * assumed about it stays (the kernel tells it of every change: tm_vcpu_flush)
 */
WASM_ENGINE(tm_vcpu_set_registers) u32 tm_vcpu_set_registers(u32 len);
/* nonzero: the page has things for this thread, which it can hand over only outside the modules */
WASM_ENGINE(tm_vcpu_inbox) u32 tm_vcpu_inbox(void);
/* the page tables changed: 0 every translation, 1 all but global pages', 2 the page of addr */
WASM_ENGINE(tm_vcpu_flush) void tm_vcpu_flush(u32 kind, u64 addr);
#define TM_FLUSH_ALL		0
#define TM_FLUSH_NONGLOBAL	1
#define TM_FLUSH_PAGE		2
/* the kernel wrote guest-physical addr..addr + len (translated code there is no longer what it was) */
WASM_ENGINE(tm_engine_written) void tm_engine_written(u64 addr, u64 len);

/* tm_engine_api::Exit::code */
#define TM_EXIT_HALTED		0
#define TM_EXIT_STOPPED		1
#define TM_EXIT_SHUTDOWN	2
#define TM_EXIT_UNSUPPORTED	3
#define TM_EXIT_SYSCALL		4
#define TM_EXIT_EXCEPTION	5

/* a processor's bytes of the shared place (tm_engine_api::shared) */
#define TM_SHARED_BYTES		4096
#define TM_SHARED_CALL		0
#define TM_SHARED_EXC_VECTOR	0
#define TM_SHARED_EXC_CODE	8
#define TM_SHARED_EXC_ADDR	16
#define TM_SHARED_PC		64
#define TM_SHARED_TEXT_LEN	72
#define TM_SHARED_TEXT		76
#define TM_SHARED_STATE		1024

/* processor `cpu`'s bytes of the shared place */
u8 *wasm_engine_shared(unsigned int cpu);
/* whether this CPU's thread has its processor yet (made at its first program) */
extern bool wasm_vcpu_made[];

#endif
