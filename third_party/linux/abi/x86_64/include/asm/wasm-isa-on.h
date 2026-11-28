/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Between this and wasm-isa-off.h, the headers of x86_64's Linux are read as
 * if compiled for x86_64 (__x86_64__): they choose by the compiler's target, and
 * the kernel is compiled for wasm64. No include guard: it opens every window.
 */
#pragma push_macro("__x86_64__")
#undef __x86_64__
#define __x86_64__ 1
