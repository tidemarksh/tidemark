/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/*
 * The user programs see their instruction set's posix_types.h: that of its Linux
 * (arch/wasm-abi/<isa>), read as if compiled for it (wasm-isa-on.h).
 */
#include <asm/wasm-isa-on.h>
#include_next <asm/posix_types.h>
#include <asm/wasm-isa-off.h>
