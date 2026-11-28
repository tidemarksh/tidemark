// SPDX-License-Identifier: GPL-2.0-only
/*
 * What the processor the engine shows has (its ID registers:
 * crates/engine/cpu/aarch64/src/sys.rs): ID_AA64PFR0_EL1's floating point and
 * Advanced SIMD, ID_AA64ISAR0_EL1 0 (none of the instructions it names), as
 * arm64's HWCAP_* and its /proc/cpuinfo say them (arch/arm64/kernel/cpuinfo.c).
 */
#include <linux/cpumask.h>
#include <linux/seq_file.h>
#include <asm/hwcap.h>

unsigned int wasm_elf_hwcap = HWCAP_FP | HWCAP_ASIMD;

/* MIDR_EL1 0x000f0000: implementer 0, the architecture in the ID registers (shown as 8) */
static int show_cpuinfo(struct seq_file *m, void *v)
{
	unsigned long cpu = (unsigned long)v - 1;

	seq_printf(m, "processor\t: %lu\n", cpu);
	seq_puts(m, "Features\t: fp asimd\n");
	seq_puts(m, "CPU implementer\t: 0x00\nCPU architecture: 8\n");
	seq_puts(m, "CPU variant\t: 0x0\nCPU part\t: 0x000\nCPU revision\t: 0\n\n");
	return 0;
}

static void *c_start(struct seq_file *m, loff_t *pos)
{
	*pos = cpumask_next(*pos - 1, cpu_online_mask);
	return *pos < nr_cpu_ids ? (void *)(unsigned long)(*pos + 1) : NULL;
}

static void *c_next(struct seq_file *m, void *v, loff_t *pos)
{
	(*pos)++;
	return c_start(m, pos);
}

static void c_stop(struct seq_file *m, void *v)
{
}

const struct seq_operations cpuinfo_op = {
	.start	= c_start,
	.next	= c_next,
	.stop	= c_stop,
	.show	= show_cpuinfo,
};
