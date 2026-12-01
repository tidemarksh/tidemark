// SPDX-License-Identifier: GPL-2.0-only
/*
 * What the processor the engine shows a program has
 * (crates/engine/cpu/riscv64): RV64GC with the bit manipulation, Zicond, Zfa,
 * Zfh, Zacas, Zabha, Zicboz; the vector unit is off for programs (its
 * instructions are not translated yet). As riscv's AT_HWCAP (the single
 * letters), its /proc/cpuinfo (arch/riscv/kernel/cpu.c) and riscv_hwprobe
 * (kernel/syscall.c) say them.
 */
#include <linux/cpumask.h>
#include <linux/seq_file.h>
#include <asm/hwcap.h>

unsigned int wasm_elf_hwcap = COMPAT_HWCAP_ISA_I | COMPAT_HWCAP_ISA_M |
			      COMPAT_HWCAP_ISA_A | COMPAT_HWCAP_ISA_F |
			      COMPAT_HWCAP_ISA_D | COMPAT_HWCAP_ISA_C;

#define WASM_ISA	"rv64imafdc_zicbom_zicboz_zicntr_zicond_zicsr_zifencei_zihintntl_" \
			"zihintpause_zimop_zaamo_zabha_zacas_zalrsc_zawrs_zfa_zfh_zfhmin_zca_" \
			"zcb_zcd_zcmop_zba_zbb_zbc_zbs"

static int show_cpuinfo(struct seq_file *m, void *v)
{
	unsigned long cpu = (unsigned long)v - 1;

	seq_printf(m, "processor\t: %lu\n", cpu);
	seq_printf(m, "hart\t\t: %lu\n", cpu);
	seq_puts(m, "isa\t\t: " WASM_ISA "\n");
	seq_puts(m, "mmu\t\t: sv48\n");
	seq_puts(m, "mvendorid\t: 0x0\nmarchid\t\t: 0x0\nmimpid\t\t: 0x0\n");
	seq_puts(m, "hart isa\t: " WASM_ISA "\n\n");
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
