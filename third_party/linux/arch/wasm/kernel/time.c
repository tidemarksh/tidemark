// SPDX-License-Identifier: GPL-2.0-only
/* Waiting: on the page's clock, not on a calibrated loop. */
#include <linux/clockchips.h>
#include <linux/clocksource.h>
#include <linux/cpumask.h>
#include <linux/percpu.h>
#include <asm/irq.h>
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

/*
 * Each CPU's timer: a deadline on the page's clock in the CPU's area; the
 * page's watcher raises the CPU's timer interrupt when it comes.
 */
static DEFINE_PER_CPU(struct clock_event_device, wasm_clockevent);

static int wasm_set_next_event(unsigned long delta,
			       struct clock_event_device *evt)
{
	struct wasm_cpu_area *a = &wasm_cpu_areas[smp_processor_id()];

	__atomic_store_n(&a->deadline, wasm_host_time_ns() + delta,
			 __ATOMIC_SEQ_CST);
	__atomic_fetch_add(&wasm_timer_changed, 1, __ATOMIC_SEQ_CST);
	__builtin_wasm_memory_atomic_notify((int *)&wasm_timer_changed, 1);
	return 0;
}

static int wasm_timer_shutdown(struct clock_event_device *evt)
{
	__atomic_store_n(&wasm_cpu_areas[smp_processor_id()].deadline,
			 U64_MAX, __ATOMIC_SEQ_CST);
	return 0;
}

void wasm_timer_interrupt(void)
{
	struct clock_event_device *evt = this_cpu_ptr(&wasm_clockevent);

	if (evt->event_handler)
		evt->event_handler(evt);
}

static void wasm_clockevent_init(unsigned int cpu)
{
	struct clock_event_device *evt = per_cpu_ptr(&wasm_clockevent, cpu);

	*evt = (struct clock_event_device) {
		.name			= "wasm",
		.features		= CLOCK_EVT_FEAT_ONESHOT,
		.rating			= 300,
		.set_next_event		= wasm_set_next_event,
		.set_state_shutdown	= wasm_timer_shutdown,
		.cpumask		= cpumask_of(cpu),
	};
	/* in nanoseconds: from 1 microsecond to about 292 years */
	clockevents_config_and_register(evt, NSEC_PER_SEC, 1000, LONG_MAX);
}

void __init time_init(void)
{
	clocksource_register_hz(&wasm_clocksource, NSEC_PER_SEC);
	wasm_clockevent_init(0);
}

/* the wall clock at boot (a machine's RTC, which the page's clock is) */
void read_persistent_clock64(struct timespec64 *ts)
{
	*ts = ns_to_timespec64(wasm_host_wall_ns());
}
