/* SPDX-License-Identifier: GPL-2.0-only */
/* The compat (32-bit programs') types: the instruction set's (asm/compat-isa.h of abi/<isa>), if it has them. */
#ifndef _ASM_WASM_COMPAT_H
#define _ASM_WASM_COMPAT_H

#ifdef CONFIG_COMPAT
#include <asm/compat-isa.h>
#else
#include <asm-generic/compat.h>
#endif

#endif
