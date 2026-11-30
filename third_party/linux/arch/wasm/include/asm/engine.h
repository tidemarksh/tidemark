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

/* stop processor `k`'s program (any thread; reason 1: at once, as an interrupt would) */
WASM_ENGINE(tm_vcpu_kick) void tm_vcpu_kick(u32 k, u32 reason);
/* nonzero: the page has things for this thread, which it can hand over only outside the modules */
WASM_ENGINE(tm_vcpu_inbox) u32 tm_vcpu_inbox(void);
/*
 * the CPU is idle: the engine lets go of its translations unused for a while;
 * nonzero: the thread is to be given back to the page (wasm_host_take_sent),
 * which lets go of the modules that are gone
 */
WASM_ENGINE(tm_vcpu_idle) u32 tm_vcpu_idle(void);
/* the page tables changed: 0 every translation, 1 all but global pages', 2 the page of addr */
WASM_ENGINE(tm_vcpu_flush) void tm_vcpu_flush(u32 kind, u64 addr);
#define TM_FLUSH_ALL		0
#define TM_FLUSH_NONGLOBAL	1
#define TM_FLUSH_PAGE		2
/* the kernel wrote guest-physical addr..addr + len (translated code there is no longer what it was) */
WASM_ENGINE(tm_engine_written) void tm_engine_written(u64 addr, u64 len);
/*
 * where guest-physical addr..addr + len is in linear memory, as the engine's
 * map has it (a device's memory placed besides the RAM: a GPU's blob in its
 * host visible region); U64_MAX: not memory
 */
WASM_ENGINE(tm_engine_locate) u64 tm_engine_locate(u64 addr, u64 len);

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
#include <linux/threads.h>

#endif
