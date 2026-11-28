// SPDX-License-Identifier: GPL-2.0-only
/*
 * The console the programs write to and read from (hvc0: Linux's console of a
 * hypervisor, drivers/tty/hvc): the page's console, which hvc polls for what
 * was typed.
 */
#include <linux/console.h>
#include <linux/err.h>
#include <linux/init.h>
#include <asm/wasm.h>

#include "hvc_console.h"

static ssize_t wasm_hvc_put(uint32_t vtermno, const u8 *buf, size_t count)
{
	wasm_host_console_write((const char *)buf, count);
	return count;
}

static ssize_t wasm_hvc_get(uint32_t vtermno, u8 *buf, size_t count)
{
	return wasm_host_console_read((char *)buf, count);
}

static const struct hv_ops wasm_hvc_ops = {
	.get_chars = wasm_hvc_get,
	.put_chars = wasm_hvc_put,
};

static int __init wasm_hvc_init(void)
{
	return PTR_ERR_OR_ZERO(hvc_alloc(0, 0, &wasm_hvc_ops, 256));
}
device_initcall(wasm_hvc_init);

static int __init wasm_hvc_console_init(void)
{
	hvc_instantiate(0, 0, &wasm_hvc_ops);
	return 0;
}
console_initcall(wasm_hvc_console_init);
