// SPDX-License-Identifier: GPL-2.0-only
/*
 * The kernel's start on its first CPU: the machine as the page's device tree
 * describes it (the memory, at its physical addresses; the command line; the
 * initramfs; the devices), and the console.
 */
#include <linux/console.h>
#include <linux/init.h>
#include <linux/initrd.h>
#include <linux/of_fdt.h>
#include <asm/smp.h>
#include <linux/memblock.h>
#include <linux/netdevice.h>
#include <linux/mm.h>
#include <linux/pfn.h>
#include <linux/sched/task.h>
#include <linux/string.h>
#include <asm/sections.h>
#include <asm/setup.h>
#include <asm/wasm.h>

/* wasm-ld's: past the kernel's data and the stack it placed after them */
extern char __heap_base[];

static phys_addr_t wasm_dtb __initdata;
extern unsigned long wasm_engine_shared_at;

/* where the page put the device tree, and the place the kernel shares with the engine */
void __init wasm_set_boot(u64 dtb, u64 shared_at)
{
	wasm_dtb = dtb;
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

	/* the machine: its memory, the command line, the initramfs, the devices */
	if (!early_init_dt_scan(__va(wasm_dtb), wasm_dtb))
		panic("wasm: the page gave no device tree at %pa", &wasm_dtb);
	setup_initial_init_mm(_stext, _etext, _edata, _end);
	*cmdline_p = boot_command_line;
	parse_early_param();

	/* page 0 (where a null pointer points), and the module's own */
	memblock_reserve(0, PAGE_ALIGN((unsigned long)__heap_base));
	early_init_fdt_reserve_self();
	reserve_initrd_mem();
	early_init_fdt_scan_reserved_mem();

	min_low_pfn = PFN_UP(memblock_start_of_DRAM());
	max_low_pfn = PFN_DOWN(memblock_end_of_DRAM());
	max_pfn = max_low_pfn;

	paging_init();
	unflatten_device_tree();
	wasm_smp_init_cpus();
}

#ifdef CONFIG_NET
/*
 * Debian's modules are built in, and run at boot (the kernel loads none);
 * natively they run when asked. The tunnels' make a fallback device in each
 * network namespace when they start (gre0, sit0, ...), which a machine that
 * did not load them has not: none are made (net.core's
 * fb_tunnels_only_for_init_net = 2).
 */
static int __init wasm_no_fallback_tunnels(void)
{
	sysctl_fb_tunnels_only_for_init_net = 2;
	return 0;
}
core_initcall(wasm_no_fallback_tunnels);
#endif
