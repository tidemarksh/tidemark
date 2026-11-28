/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * The user programs see their instruction set's bpf_perf_event.h: that of its Linux
 * (arch/wasm-abi/<isa>), read as if compiled for it (wasm-isa-on.h).
 */
#include <asm/wasm-isa-on.h>
#include_next <asm/bpf_perf_event.h>
#include <asm/wasm-isa-off.h>
