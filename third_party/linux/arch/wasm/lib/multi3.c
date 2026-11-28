// SPDX-License-Identifier: GPL-2.0-only
/*
 * The 128-bit multiplication clang calls for __int128 on wasm64 (compiler-rt's
 * __multi3, which the kernel is not linked with).
 */
#include <linux/types.h>

typedef unsigned __int128 u128_t;

u128_t __multi3(u128_t a, u128_t b)
{
	u64 al = (u64)a, ah = (u64)(a >> 64);
	u64 bl = (u64)b, bh = (u64)(b >> 64);
	u64 a0 = (u32)al, a1 = al >> 32, b0 = (u32)bl, b1 = bl >> 32;
	u64 p00 = a0 * b0, p01 = a0 * b1, p10 = a1 * b0, p11 = a1 * b1;
	u64 mid = (p00 >> 32) + (u32)p01 + (u32)p10;
	u64 lo = (mid << 32) | (u32)p00;
	u64 hi = p11 + (p01 >> 32) + (p10 >> 32) + (mid >> 32);

	hi += al * bh + ah * bl;
	return ((u128_t)hi << 64) | lo;
}
