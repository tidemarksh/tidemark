//! The high precision event timer (HPET) at 0xFED00000: a 64-bit main counter at 100 MHz and three comparators that
//! interrupt through the I/O APIC, with the legacy replacement route (timer 0 for the 8254's line 0, timer 1 for the
//! RTC's line 8). Written from Intel's IA-PC HPET specification 1.0a. Like the 8254, it is computed from the
//! machine's clock when it is looked at.

pub const HPET_BASE: u64 = 0xfed0_0000;
pub const HPET_SIZE: u64 = 0x400;
/// The main counter's period, in femtoseconds (100 MHz).
const PERIOD_FS: u64 = 10_000_000;
const TIMERS: usize = 3;
/// The I/O APIC pins a timer may be routed to (bits of the route capability): 20 to 23, which no ISA device uses.
const ROUTE_CAP: u32 = 0x00f0_0000;

/// General configuration: the counter runs, and the legacy replacement route.
const ENABLE: u64 = 1 << 0;
const LEGACY: u64 = 1 << 1;
/// Timer configuration bits.
const T_LEVEL: u64 = 1 << 1;
const T_ENABLE: u64 = 1 << 2;
const T_PERIODIC: u64 = 1 << 3;
const T_PERIODIC_CAP: u64 = 1 << 4;
const T_64_CAP: u64 = 1 << 5;
const T_VAL_SET: u64 = 1 << 6;
const T_32BIT: u64 = 1 << 8;
const T_WRITABLE: u64 = T_LEVEL | T_ENABLE | T_PERIODIC | T_VAL_SET | T_32BIT | (0x1f << 9);

fn ticks(ns: u64) -> u64 {
    (ns as u128 * 1_000_000 / PERIOD_FS as u128) as u64
}
fn ns_of(ticks: u64) -> u64 {
    (ticks as u128 * PERIOD_FS as u128 / 1_000_000) as u64
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default)]
struct Timer {
    config: u64,
    comparator: u64,
    /// periodic mode: the period last written to the comparator
    period: u64,
    /// the main counter's value up to which this timer has been looked at
    seen: u64,
}

impl Timer {
    fn mask(&self) -> u64 {
        if self.config & T_32BIT != 0 {
            0xffff_ffff
        } else {
            u64::MAX
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Hpet {
    config: u64,
    /// level-triggered timers whose interrupt is active (write 1 to clear)
    status: u64,
    /// the main counter: its value at `since` (guest ns); it counts from there while enabled
    counter: u64,
    since: u64,
    timers: [Timer; TIMERS],
    /// the line each timer drives now (for edges and levels), by I/O APIC pin
    lines: [Option<(usize, bool)>; TIMERS],
}

impl Default for Hpet {
    fn default() -> Self {
        Self::new()
    }
}

/// An interrupt line a timer drives: the I/O APIC pin (and the ISA line, for the legacy route), its level.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub pin: usize,
    pub high: bool,
    /// an edge-triggered timer pulses its line
    pub pulse: bool,
}

impl Hpet {
    pub fn new() -> Hpet {
        let timer = Timer {
            config: T_PERIODIC_CAP | T_64_CAP | ((ROUTE_CAP as u64) << 32),
            ..Default::default()
        };
        let mut timers = [timer; TIMERS];
        // (only timer 0 can be periodic on most chipsets; here every one can, the capability says so)
        timers[1].config |= T_PERIODIC_CAP;
        Hpet {
            config: 0,
            status: 0,
            counter: 0,
            since: 0,
            timers,
            lines: [None; TIMERS],
        }
    }

    fn running(&self) -> bool {
        self.config & ENABLE != 0
    }

    fn counter_at(&self, now: u64) -> u64 {
        if self.running() {
            self.counter
                .wrapping_add(ticks(now.saturating_sub(self.since)))
        } else {
            self.counter
        }
    }

    /// The legacy replacement route is on: the 8254 and the RTC do not interrupt.
    pub fn legacy(&self) -> bool {
        self.config & LEGACY != 0
    }

    /// The I/O APIC pin timer `n` interrupts on.
    fn pin(&self, n: usize) -> usize {
        if self.legacy() && n < 2 {
            // timer 0 for line 0 (I/O APIC pin 2), timer 1 for line 8
            return if n == 0 { 2 } else { 8 };
        }
        ((self.timers[n].config >> 9) & 0x1f) as usize
    }

    pub fn read(&mut self, off: u64, size: u32, now: u64) -> u64 {
        let reg = off & !7;
        let v = match reg {
            // revision 1, 3 timers, 64-bit counter, legacy route capable, vendor Intel; the period
            0x00 => {
                0x01 | (((TIMERS as u64) - 1) << 8)
                    | (1 << 13)
                    | (1 << 15)
                    | (0x8086 << 16)
                    | (PERIOD_FS << 32)
            }
            0x10 => self.config,
            0x20 => self.status,
            0xf0 => self.counter_at(now),
            _ if (0x100..0x100 + 0x20 * TIMERS as u64).contains(&reg) => {
                let t = &self.timers[((reg - 0x100) / 0x20) as usize];
                match (reg - 0x100) % 0x20 {
                    0x00 => t.config & !T_VAL_SET,
                    0x08 => t.comparator & t.mask(),
                    _ => 0,
                }
            }
            _ => 0,
        };
        let v = v >> (8 * (off & 7));
        if size >= 8 {
            v
        } else {
            v & ((1u64 << (8 * size)) - 1)
        }
    }

    /// A write of `size` bytes at `off`; then look at the timers.
    pub fn write(&mut self, off: u64, size: u32, value: u64, now: u64) {
        let reg = off & !7;
        let shift = 8 * (off & 7);
        let mask = if size >= 8 {
            u64::MAX
        } else {
            ((1u64 << (8 * size)) - 1) << shift
        };
        let merge = |old: u64| (old & !mask) | ((value << shift) & mask);
        match reg {
            0x10 => {
                let was = self.running();
                let counter = self.counter_at(now);
                self.config = merge(self.config) & (ENABLE | LEGACY);
                if was != self.running() {
                    self.counter = counter;
                    self.since = now;
                }
            }
            0x20 => {
                let cleared = (value << shift) & mask;
                self.status &= !cleared;
            }
            0xf0 => {
                // (the main counter is written while it is stopped)
                self.counter = merge(self.counter_at(now));
                self.since = now;
                for t in &mut self.timers {
                    t.seen = self.counter;
                }
            }
            _ if (0x100..0x100 + 0x20 * TIMERS as u64).contains(&reg) => {
                let n = ((reg - 0x100) / 0x20) as usize;
                let counter = self.counter_at(now);
                let t = &mut self.timers[n];
                match (reg - 0x100) % 0x20 {
                    0x00 => {
                        let c = merge(t.config);
                        t.config = (t.config & !T_WRITABLE) | (c & T_WRITABLE);
                        if t.config & T_LEVEL == 0 {
                            self.status &= !(1 << n);
                        }
                    }
                    0x08 => {
                        let v = merge(t.comparator) & t.mask();
                        if t.config & T_PERIODIC == 0 {
                            t.comparator = v;
                        } else {
                            // periodic: a write sets the period; with VAL_SET it also sets the next comparison (a
                            // driver writes the first comparison with VAL_SET, then the period)
                            if t.config & T_VAL_SET != 0 {
                                t.comparator = v;
                            }
                            t.period = v;
                        }
                        t.config &= !T_VAL_SET;
                        t.seen = counter;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The lines the timers drive, up to `now`: a timer whose comparator the counter passed interrupts.
    pub fn poll(&mut self, now: u64) -> Vec<Line> {
        let mut out = Vec::new();
        if !self.running() {
            return out;
        }
        let counter = self.counter_at(now);
        for n in 0..TIMERS {
            let pin = self.pin(n);
            let t = &mut self.timers[n];
            let m = t.mask();
            let passed = |from: u64, to: u64, at: u64| {
                // `at` lies in (from, to], counting modulo the comparator's width
                let (span, d) = ((to.wrapping_sub(from)) & m, (at.wrapping_sub(from)) & m);
                d != 0 && d <= span
            };
            let fired = passed(t.seen & m, counter & m, t.comparator);
            if fired && t.config & T_PERIODIC != 0 && t.period > 0 {
                // the next comparison: the first period end after the counter
                while passed(t.seen & m, counter & m, t.comparator) {
                    t.comparator = t.comparator.wrapping_add(t.period) & m;
                }
            }
            t.seen = counter;
            if !fired || t.config & T_ENABLE == 0 {
                continue;
            }
            if t.config & T_LEVEL != 0 {
                self.status |= 1 << n;
                out.push(Line {
                    pin,
                    high: true,
                    pulse: false,
                });
            } else {
                out.push(Line {
                    pin,
                    high: true,
                    pulse: true,
                });
            }
        }
        // level-triggered timers whose status was cleared lower their lines
        for n in 0..TIMERS {
            let level = self.timers[n].config & T_LEVEL != 0;
            let high = level && self.status & (1 << n) != 0;
            let pin = self.pin(n);
            if level && self.lines[n] == Some((pin, true)) && !high {
                out.push(Line {
                    pin,
                    high: false,
                    pulse: false,
                });
            }
            self.lines[n] = level.then_some((pin, high));
        }
        out
    }

    /// When a timer next interrupts (guest ns), for the machine to look then.
    pub fn next_event(&self, now: u64) -> Option<u64> {
        if !self.running() {
            return None;
        }
        let counter = self.counter_at(now);
        self.timers
            .iter()
            .filter(|t| t.config & T_ENABLE != 0)
            .map(|t| {
                let m = t.mask();
                let d = t.comparator.wrapping_sub(counter) & m;
                now + ns_of(d.max(1))
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn counter_and_a_one_shot_timer() {
        let mut h = Hpet::new();
        assert_eq!(h.read(0x04, 4, 0), PERIOD_FS);
        assert_eq!(h.read(0xf0, 8, 5 * MS), 0, "stopped");
        h.write(0x10, 8, ENABLE, 0);
        assert_eq!(h.read(0xf0, 8, MS), 100_000);
        // timer 2, edge, routed to pin 21, at 2 ms
        h.write(0x140, 8, T_ENABLE | (21 << 9), MS);
        h.write(0x148, 8, 200_000, MS);
        assert!(h.poll(MS + MS / 2).is_empty());
        assert_eq!(h.next_event(MS + MS / 2), Some(2 * MS));
        assert_eq!(
            h.poll(2 * MS + 10),
            vec![Line {
                pin: 21,
                high: true,
                pulse: true
            }]
        );
        assert!(h.poll(3 * MS).is_empty(), "one shot");
    }

    #[test]
    fn periodic_legacy_timer_0() {
        let mut h = Hpet::new();
        h.write(0x10, 8, ENABLE | LEGACY, 0);
        // periodic, 1 ms
        h.write(0x100, 8, T_ENABLE | T_PERIODIC | T_VAL_SET, 0);
        h.write(0x108, 8, 100_000, 0);
        h.write(0x108, 8, 100_000, 0);
        let mut fired = 0;
        for k in 1..=10 {
            for l in h.poll(k * MS + 10) {
                assert_eq!(l.pin, 2);
                fired += 1;
            }
        }
        assert_eq!(fired, 10);
        // level-triggered: the line stays high until the status bit is cleared
        h.write(0x100, 8, T_ENABLE | T_PERIODIC | T_LEVEL, 10 * MS);
        assert_eq!(
            h.poll(11 * MS + 10),
            vec![Line {
                pin: 2,
                high: true,
                pulse: false
            }]
        );
        assert_eq!(h.read(0x20, 8, 11 * MS), 1);
        h.write(0x20, 8, 1, 11 * MS);
        assert_eq!(
            h.poll(11 * MS + 20),
            vec![Line {
                pin: 2,
                high: false,
                pulse: false
            }]
        );
    }
}
