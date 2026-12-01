/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Between this and wasm-isa-off.h, the headers of riscv's Linux are read as if
 * compiled for RV64 (__riscv, __riscv_xlen 64): they choose by the compiler's
 * target, and the kernel is compiled for wasm64. No include guard: it opens
 * every window.
 */
#pragma push_macro("__riscv")
#pragma push_macro("__riscv_xlen")
#undef __riscv
#undef __riscv_xlen
#define __riscv 1
#define __riscv_xlen 64
