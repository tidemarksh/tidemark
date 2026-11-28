// SPDX-License-Identifier: GPL-2.0-only
/*
 * /proc/cpuinfo. For now the processors' numbers only; the rest (vendor,
 * family, flags) will be what the engine's CPUID answers.
 */
#include <linux/cpumask.h>
#include <linux/seq_file.h>

/* ELF's AT_HWCAP: CPUID's leaf 1 EDX, from the engine (0 until it is asked) */
unsigned int wasm_elf_hwcap;

static int show_cpuinfo(struct seq_file *m, void *v)
{
	unsigned long cpu = (unsigned long)v - 1;

	seq_printf(m, "processor\t: %lu\n\n", cpu);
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
