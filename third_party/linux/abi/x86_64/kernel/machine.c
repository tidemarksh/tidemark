// SPDX-License-Identifier: GPL-2.0-only
/*
 * The engine's questions to the machine around x86-64's processors
 * (crates/engine/wasm/src/machine.rs: their names and types, in this order).
 * The machine is the kernel: in user mode a program reaches no device, port,
 * MSR or CR8 (the processor faults first); it reads the time-stamp counter,
 * random numbers, and CPUID, which shows the CPU the system product's
 * machine shows (crates/system/platform/x86_64-q35/src/cpuid.rs, whose
 * additions to the CPU's own leaves this repeats: a TSC of 2 GHz, one package
 * of the CPUs, the APIC IDs, the hypervisor's signature, the brand).
 */
#include <linux/cpumask.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/random.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/machine-isa.h>
#include <asm/wasm.h>

WASM_ENGINE(tm_cpu_cpuid) void tm_cpu_cpuid(u32 leaf, u32 subleaf, u64 at);

#define TM_M(name) __attribute__((export_name(#name)))

#define TSC_HZ		2000000000ULL
#define CRYSTAL_HZ	25000000ULL

static void unreachable_question(const char *what)
{
	pr_warn_once("wasm: the engine asked the machine about %s in user mode\n", what);
}

TM_M(tm_m_mmio_read) u64 tm_m_mmio_read(u64 addr, u32 size)
{
	unreachable_question("device memory");
	return 0;
}

TM_M(tm_m_mmio_write) void tm_m_mmio_write(u64 addr, u32 size, u64 value)
{
	unreachable_question("device memory");
}

TM_M(tm_m_io_in) u32 tm_m_io_in(u32 port, u32 size)
{
	unreachable_question("a port");
	return 0;
}

TM_M(tm_m_io_out) void tm_m_io_out(u32 port, u32 size, u32 value)
{
	unreachable_question("a port");
}

/* the time-stamp counter: 2 GHz on the page's clock */
TM_M(tm_m_tsc) u64 tm_m_tsc(void)
{
	return wasm_host_time_ns() * (TSC_HZ / 1000000000ULL);
}

/* no MSR is the machine's */
TM_M(tm_m_msr_read) u32 tm_m_msr_read(u32 msr)
{
	return 0;
}

TM_M(tm_m_msr_write) u32 tm_m_msr_write(u32 msr, u64 value)
{
	return 0;
}

TM_M(tm_m_cr8_read) u64 tm_m_cr8_read(void)
{
	return 0;
}

TM_M(tm_m_cr8_write) void tm_m_cr8_write(u64 value)
{
}

static u32 s4(const char *b)
{
	u32 v;

	memcpy(&v, b, 4);
	return v;
}

TM_M(tm_m_cpuid) void tm_m_cpuid(u32 leaf, u32 subleaf)
{
	unsigned int cpu = wasm_get_cpu();
	u8 *at = wasm_engine_shared(cpu) + TM_SHARED_CALL;
	u32 r[4];

	tm_cpu_cpuid(leaf, subleaf, __pa(at));
	memcpy(r, at, sizeof(r));
	switch (leaf) {
	case 1:
		/* the APIC ID, one logical processor of one package, the hypervisor */
		r[1] |= (cpu << 24) | (1 << 16);
		r[2] |= 1U << 31;
		if (num_possible_cpus() > 1) {
			r[1] = (r[1] & ~(0xffU << 16)) | (num_possible_cpus() << 16);
			r[3] |= 1 << 28;
		}
		break;
	case 4:
		if (r[0] && num_possible_cpus() > 1) {
			r[0] |= (num_possible_cpus() - 1) << 26;
			if (((r[0] >> 5) & 7) == 3)
				r[0] |= (num_possible_cpus() - 1) << 14;
		}
		break;
	case 0x15:
		r[0] = 1;
		r[1] = TSC_HZ / CRYSTAL_HZ;
		r[2] = CRYSTAL_HZ;
		r[3] = 0;
		break;
	case 0x16:
		r[0] = TSC_HZ / 1000000;
		r[1] = TSC_HZ / 1000000;
		r[2] = 100;
		r[3] = 0;
		break;
	case 0x40000000:
		r[0] = 0x40000001;
		r[1] = s4("Tide");
		r[2] = s4("mark");
		r[3] = s4("VMM\0");
		break;
	case 0x80000002 ... 0x80000004: {
		static const char brand[48] = "Tidemark Virtual CPU @ 2.00GHz";

		memcpy(r, brand + (leaf - 0x80000002) * 16, 16);
		break;
	}
	}
	memcpy(at, r, sizeof(r));
}

TM_M(tm_m_random) u64 tm_m_random(void)
{
	return get_random_u64();
}

/* interrupts are the kernel's: none goes to a program */
TM_M(tm_m_pending_interrupt) s32 tm_m_pending_interrupt(void)
{
	return -1;
}

TM_M(tm_m_acknowledge_interrupt) void tm_m_acknowledge_interrupt(u32 vector)
{
}
