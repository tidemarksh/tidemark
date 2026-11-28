// SPDX-License-Identifier: GPL-2.0-only
/*
 * The kernel's start on its first CPU: the memory it was given (all of the
 * guest's memory, at its physical addresses), the command line, the console.
 */
#include <linux/console.h>
#include <linux/init.h>
#include <linux/initrd.h>
#include <linux/memblock.h>
#include <linux/mm.h>
#include <linux/pfn.h>
#include <linux/sched/task.h>
#include <linux/string.h>
#include <asm/sections.h>
#include <asm/setup.h>
#include <asm/wasm.h>

/* wasm-ld's: past the kernel's data and the stack it placed after them */
extern char __heap_base[];

static u64 wasm_memory_size __initdata;
static u64 wasm_initrd_at __initdata, wasm_initrd_size __initdata;
extern unsigned long wasm_engine_shared_at;

void __init wasm_set_boot(u64 memory, u64 initrd_at, u64 initrd_size,
			  u64 shared_at)
{
	wasm_memory_size = memory;
	wasm_initrd_at = initrd_at;
	wasm_initrd_size = initrd_size;
	wasm_engine_shared_at = shared_at;
}

static void wasm_boot_console_write(struct console *con, const char *s,
				    unsigned int n)
{
	wasm_host_console_write(s, n);
}

/* the page's console until a device's: it replays what was printed before */
static struct console wasm_boot_console = {
	.name	= "wasmboot",
	.write	= wasm_boot_console_write,
	.flags	= CON_PRINTBUFFER | CON_BOOT | CON_ANYTIME,
	.index	= -1,
};

void __init setup_arch(char **cmdline_p)
{
	register_console(&wasm_boot_console);

	*cmdline_p = boot_command_line;
	setup_initial_init_mm(_stext, _etext, _edata, _end);

	memblock_add(0, wasm_memory_size);
	/* page 0 (where a null pointer points), and the module's own */
	memblock_reserve(0, PAGE_ALIGN((unsigned long)__heap_base));

#ifdef CONFIG_BLK_DEV_INITRD
	/* the initramfs the page put in the guest's memory */
	if (wasm_initrd_size) {
		memblock_reserve(wasm_initrd_at, wasm_initrd_size);
		initrd_start = (unsigned long)__va(wasm_initrd_at);
		initrd_end = initrd_start + wasm_initrd_size;
	}
#endif

	min_low_pfn = PFN_UP(memblock_start_of_DRAM());
	max_low_pfn = PFN_DOWN(memblock_end_of_DRAM());
	max_pfn = max_low_pfn;

	paging_init();
}
