//! Google's goldfish real-time clock (Linux's `rtc-goldfish`, `google,goldfish-rtc`), as RISC-V's virt machine has
//! it: the time in nanoseconds since 1970, which the guest may set, and one alarm.

/// Register offsets.
const TIME_LOW: u64 = 0x00;
const TIME_HIGH: u64 = 0x04;
const ALARM_LOW: u64 = 0x08;
const ALARM_HIGH: u64 = 0x0c;
const IRQ_ENABLED: u64 = 0x10;
const CLEAR_ALARM: u64 = 0x14;
const ALARM_STATUS: u64 = 0x18;
const CLEAR_INTERRUPT: u64 = 0x1c;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct GoldfishRtc {
    /// the guest's time minus the machine's elapsed time (ns since 1970 at the machine's start)
    offset: u64,
    /// the high half of the time, latched by a read of the low half
    time_high: u32,
    /// the high half of an alarm or a time being set, written before the low half
    alarm_high: u32,
    time_set_high: u32,
    /// the alarm (ns since 1970), whether it is armed, whether it fired, whether it interrupts
    alarm: u64,
    armed: bool,
    fired: bool,
    irq_enabled: bool,
}

impl GoldfishRtc {
    /// A clock that starts at `epoch_ns` (the host's wall clock at the machine's start).
    pub fn new(epoch_ns: u64) -> GoldfishRtc {
        GoldfishRtc {
            offset: epoch_ns,
            ..Default::default()
        }
    }

    fn now(&self, elapsed_ns: u64) -> u64 {
        self.offset.wrapping_add(elapsed_ns)
    }

    /// The alarm fires once the time reaches it.
    pub fn tick(&mut self, elapsed_ns: u64) {
        if self.armed && self.now(elapsed_ns) >= self.alarm {
            self.armed = false;
            self.fired = true;
        }
    }

    /// The interrupt line.
    pub fn irq(&self) -> bool {
        self.fired && self.irq_enabled
    }

    /// When the armed alarm fires, as the machine's elapsed time (ns), if one is armed.
    pub fn next_ns(&self) -> Option<u64> {
        self.armed.then(|| self.alarm.saturating_sub(self.offset))
    }

    /// A 32-bit read at `off`, `elapsed_ns` into the machine's run.
    pub fn read(&mut self, off: u64, elapsed_ns: u64) -> u32 {
        self.tick(elapsed_ns);
        match off {
            TIME_LOW => {
                let t = self.now(elapsed_ns);
                self.time_high = (t >> 32) as u32;
                t as u32
            }
            TIME_HIGH => self.time_high,
            ALARM_LOW => self.alarm as u32,
            ALARM_HIGH => (self.alarm >> 32) as u32,
            IRQ_ENABLED => self.irq_enabled as u32,
            ALARM_STATUS => self.armed as u32,
            _ => 0,
        }
    }

    /// A 32-bit write at `off`.
    pub fn write(&mut self, off: u64, v: u32, elapsed_ns: u64) {
        match off {
            // (the time is set by its high half, then its low half)
            TIME_LOW => {
                let t = (self.time_set_high as u64) << 32 | v as u64;
                self.offset = t.wrapping_sub(elapsed_ns);
            }
            TIME_HIGH => self.time_set_high = v,
            ALARM_LOW => {
                self.alarm = (self.alarm_high as u64) << 32 | v as u64;
                self.armed = true;
                self.fired = false;
            }
            ALARM_HIGH => self.alarm_high = v,
            IRQ_ENABLED => self.irq_enabled = v & 1 != 0,
            CLEAR_ALARM => self.armed = false,
            CLEAR_INTERRUPT => self.fired = false,
            _ => {}
        }
        self.tick(elapsed_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_goes_on_is_set_and_alarms() {
        let mut r = GoldfishRtc::new(1_000_000_000_000);
        let lo = r.read(TIME_LOW, 5) as u64;
        let hi = r.read(TIME_HIGH, 5) as u64;
        assert_eq!(hi << 32 | lo, 1_000_000_000_005);
        // set to 2^33 ns at elapsed 10
        r.write(TIME_HIGH, 2, 10);
        r.write(TIME_LOW, 0, 10);
        assert_eq!(r.read(TIME_LOW, 20), 10);
        assert_eq!(r.read(TIME_HIGH, 20), 2);
        // an alarm 100 ns on
        r.write(IRQ_ENABLED, 1, 20);
        r.write(ALARM_HIGH, 2, 20);
        r.write(ALARM_LOW, 110, 20);
        assert_eq!(r.next_ns(), Some(120));
        r.tick(119);
        assert!(!r.irq());
        r.tick(120);
        assert!(r.irq());
        r.write(CLEAR_INTERRUPT, 1, 121);
        assert!(!r.irq());
    }
}
