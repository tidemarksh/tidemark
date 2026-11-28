/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Devices are not in memory: a read or write of a device's registers is a call
 * to the devices' wasm module (imported as "devices": crates/user/wasm), with
 * the guest-physical address (the address ioremap() returns is that address,
 * which only these functions take).
 */
#ifndef _ASM_WASM_IO_H
#define _ASM_WASM_IO_H

#include <linux/types.h>

#define WASM_DEVICES(name) __attribute__((import_module("devices"), import_name(#name)))

WASM_DEVICES(mmio_read) u64 wasm_mmio_read(unsigned long addr, unsigned int size);
WASM_DEVICES(mmio_write) void wasm_mmio_write(unsigned long addr, unsigned int size, u64 value);

#define __raw_readb(a)		((u8)wasm_mmio_read((unsigned long)(a), 1))
#define __raw_readw(a)		((u16)wasm_mmio_read((unsigned long)(a), 2))
#define __raw_readl(a)		((u32)wasm_mmio_read((unsigned long)(a), 4))
#define __raw_readq(a)		((u64)wasm_mmio_read((unsigned long)(a), 8))
#define __raw_writeb(v, a)	wasm_mmio_write((unsigned long)(a), 1, (v))
#define __raw_writew(v, a)	wasm_mmio_write((unsigned long)(a), 2, (v))
#define __raw_writel(v, a)	wasm_mmio_write((unsigned long)(a), 4, (v))
#define __raw_writeq(v, a)	wasm_mmio_write((unsigned long)(a), 8, (v))

static inline void __iomem *ioremap(phys_addr_t addr, size_t size)
{
	return (void __iomem *)(unsigned long)addr;
}
#define ioremap ioremap

static inline void iounmap(volatile void __iomem *addr)
{
}
#define iounmap iounmap

#include <asm-generic/io.h>

#endif
