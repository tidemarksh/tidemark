// SPDX-License-Identifier: GPL-2.0-only
/* Waiting: on the page's clock, not on a calibrated loop. */
#include <linux/clocksource.h>
#include <linux/delay.h>
#include <linux/init.h>
#include <linux/time.h>
#include <asm/processor.h>
#include <asm/wasm.h>

static void wasm_wait_ns(u64 ns)
{
	u64 end = wasm_host_time_ns() + ns;

	while (wasm_host_time_ns() < end)
		cpu_relax();
}

/* a "loop" of the delay functions is a nanosecond */
void calibrate_delay(void)
{
	loops_per_jiffy = NSEC_PER_SEC / HZ;
}

void __delay(unsigned long loops)
{
	wasm_wait_ns(loops);
}

/* xloops: microseconds or nanoseconds times 2^32 / 10^6 or 10^9 (asm-generic/delay.h) */
void __const_udelay(unsigned long xloops)
{
	wasm_wait_ns(((u64)xloops * NSEC_PER_SEC) >> 32);
}

void __udelay(unsigned long usecs)
{
	wasm_wait_ns((u64)usecs * NSEC_PER_USEC);
}

void __ndelay(unsigned long nsecs)
{
	wasm_wait_ns(nsecs);
}

/* the page's monotonic clock, in nanoseconds */
static u64 wasm_clocksource_read(struct clocksource *cs)
{
	return wasm_host_time_ns();
}

static struct clocksource wasm_clocksource = {
	.name	= "wasm",
	.rating	= 300,
	.read	= wasm_clocksource_read,
	.mask	= CLOCKSOURCE_MASK(64),
	.flags	= CLOCK_SOURCE_IS_CONTINUOUS,
};

void __init time_init(void)
{
	clocksource_register_hz(&wasm_clocksource, NSEC_PER_SEC);
}
