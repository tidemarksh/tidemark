// SPDX-License-Identifier: GPL-2.0-only
/*
 * The engine's questions to the machine around RISC-V's processors
 * (crates/engine/wasm/src/machine.rs: their names and types, in this order).
 * The machine is the kernel: at U-mode a program reaches no device and no SBI
 * call (an ECALL stops the run); it reads the time (scounteren.TM lets it),
 * which counts at the system product's machine's timebase
 * (crates/system/platform/riscv64-virt/src/layout.rs: 10 MHz). Its interrupts
 * are the kernel's (the run stops for them): the processor's own lines are
 * low.
 */
#include <linux/math64.h>
#include <linux/printk.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/machine-isa.h>
#include <asm/wasm.h>

#define TM_M(name) __attribute__((export_name(#name)))

/* the timebase (riscv_hwprobe's TIME_CSR_FREQ says it too) */
#define TIMEBASE	10000000ULL
#define CSR_TIME	0xc01

static void unreachable_question(const char *what)
{
	pr_warn_once("wasm: the engine asked the machine about %s at U-mode\n", what);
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

/* a CSR the machine has: its value at this CPU's shared place, and 1 (0: the processor decides) */
TM_M(tm_m_csr_read) u32 tm_m_csr_read(u32 csr)
{
	u8 *at = wasm_engine_shared(wasm_get_cpu()) + TM_SHARED_CALL;
	u64 v;

	if (csr != CSR_TIME)
		return 0;
	/* (the page's clock in the timebase's ticks) */
	v = mul_u64_u32_div(wasm_host_time_ns(), TIMEBASE / 1000, 1000000);
	memcpy(at, &v, sizeof(v));
	return 1;
}

/* (U-mode writes none of the machine's CSRs) */
TM_M(tm_m_csr_write) u32 tm_m_csr_write(u32 csr, u64 value)
{
	return 0;
}

/* an ECALL at U-mode stops the run: no SBI call reaches the machine */
TM_M(tm_m_sbi) u32 tm_m_sbi(void)
{
	unreachable_question("an SBI call");
	return 0;
}

TM_M(tm_m_interrupts) u64 tm_m_interrupts(void)
{
	return 0;
}

TM_M(tm_m_enabled) void tm_m_enabled(u64 sie)
{
}
