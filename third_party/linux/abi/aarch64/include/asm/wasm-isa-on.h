/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Between this and wasm-isa-off.h, the headers of aarch64's Linux are read as
 * if compiled for aarch64 (__aarch64__): they choose by the compiler's target, and
 * the kernel is compiled for wasm64. No include guard: it opens every window.
 */
#pragma push_macro("__aarch64__")
#undef __aarch64__
#define __aarch64__ 1
