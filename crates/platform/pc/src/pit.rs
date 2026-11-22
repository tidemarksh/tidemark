//! The 8254 programmable interval timer (ports 0x40 to 0x43) and the system control port B (0x61: the gate of
//! channel 2, its output, the refresh toggle). Written from Intel's 8254 data sheet. Counting is computed from the
//! machine's clock when it is looked at; nothing ticks.
//!
//! Channel 0's output is ISA line 0 (the 8259's line 0, the I/O APIC's pin 2); channel 2 gates the speaker and is
//! read through port 0x61 (operating systems use it to measure the processor's clock).

/// The input clock of the counters (Hz).
pub const PIT_HZ: u64 = 1_193_182;

fn ticks(ns: u64) -> u64 {
    (ns as u128 * PIT_HZ as u128 / 1_000_000_000) as u64
}
fn ns_of(ticks: u64) -> u64 {
    (ticks as u128 * 1_000_000_000 / PIT_HZ as u128) as u64
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct Channel {
    mode: u8,
    /// 1: LSB only, 2: MSB only, 3: LSB then MSB
    access: u8,
    /// the count loaded (0 stands for 65536)
    reload: u32,
    /// the guest time at which counting from `reload` began; None: not counting (no count loaded, or gate low)
    start: Option<u64>,
    /// the LSB of a two-byte write, waiting for the MSB
    write_lsb: Option<u8>,
    /// a latched count, and the byte of it to read next
    latch: Option<u16>,
    latch_msb_next: bool,
    /// a two-byte read of the live count: the MSB is next
    read_msb_next: bool,
    status: Option<u8>,
    gate: bool,
    /// the count loaded but not yet transferred to the counter (status bit 6)
    null_count: bool,
    /// output edges counted so far, for the interrupt of channel 0
    edges_seen: u64,
}

impl Channel {
    fn period(&self) -> u64 {
        if self.reload == 0 {
            65536
        } else {
            self.reload as u64
        }
    }

    fn elapsed(&self, now: u64) -> Option<u64> {
        self.start.map(|s| ticks(now.saturating_sub(s)))
    }

    /// The counter's current value.
    fn count(&self, now: u64) -> u16 {
        let Some(t) = self.elapsed(now) else {
            return self.reload as u16;
        };
        let p = self.period();
        match self.mode {
            2 => (p - t % p) as u16,
            // square wave: the counter counts down by two, twice per period
            3 => {
                let half = p.div_ceil(2);
                (2 * (half - (t % p) % half)) as u16
            }
            // one-shot modes: the counter wraps after the terminal count
            _ => (p.wrapping_sub(t) & 0xffff) as u16,
        }
    }

    /// The output's level.
    fn out(&self, now: u64) -> bool {
        let Some(t) = self.elapsed(now) else {
            // before counting: high in every mode but 0
            return self.mode != 0;
        };
        let p = self.period();
        match self.mode {
            0 | 1 => t >= p,
            2 => t % p != p - 1,
            3 => t % p < p.div_ceil(2),
            4 | 5 => t != p,
            _ => true,
        }
    }

    /// Rising edges of the output from the start of counting up to `now` (the interrupt of channel 0).
    fn edges(&self, now: u64) -> u64 {
        let Some(t) = self.elapsed(now) else { return 0 };
        let p = self.period();
        match self.mode {
            0 | 1 => (t >= p) as u64,
            2 | 3 => t / p,
            _ => 0,
        }
    }

    /// When the output next rises, after `now` (guest ns).
    fn next_edge(&self, now: u64) -> Option<u64> {
        let s = self.start?;
        let t = ticks(now.saturating_sub(s));
        let p = self.period();
        let at = match self.mode {
            0 | 1 if t < p => p,
            2 | 3 => (t / p + 1) * p,
            _ => return None,
        };
        Some(s + ns_of(at))
    }

    fn load(&mut self, now: u64) {
        self.null_count = false;
        self.edges_seen = 0;
        // modes 1 and 5 wait for a rising edge of the gate; the others count while the gate is high
        self.start = if self.gate && self.mode != 1 && self.mode != 5 {
            Some(now)
        } else {
            None
        };
    }

    fn write(&mut self, v: u8, now: u64) {
        match self.access {
            1 => {
                self.reload = v as u32;
                self.load(now);
            }
            2 => {
                self.reload = (v as u32) << 8;
                self.load(now);
            }
            _ => match self.write_lsb.take() {
                None => {
                    self.write_lsb = Some(v);
                    self.null_count = true;
                    // (mode 0: the first byte stops the count, the output goes low)
                    if self.mode == 0 {
                        self.start = None;
                    }
                }
                Some(lsb) => {
                    self.reload = lsb as u32 | ((v as u32) << 8);
                    self.load(now);
                }
            },
        }
    }

    fn read(&mut self, now: u64) -> u8 {
        if let Some(s) = self.status.take() {
            return s;
        }
        if let Some(l) = self.latch {
            let b = match self.access {
                1 => {
                    self.latch = None;
                    l as u8
                }
                2 => {
                    self.latch = None;
                    (l >> 8) as u8
                }
                _ => {
                    if self.latch_msb_next {
                        self.latch = None;
                        self.latch_msb_next = false;
                        (l >> 8) as u8
                    } else {
                        self.latch_msb_next = true;
                        l as u8
                    }
                }
            };
            return b;
        }
        let c = self.count(now);
        match self.access {
            1 => c as u8,
            2 => (c >> 8) as u8,
            _ => {
                self.read_msb_next = !self.read_msb_next;
                if self.read_msb_next {
                    c as u8
                } else {
                    (c >> 8) as u8
                }
            }
        }
    }

    fn set_gate(&mut self, high: bool, now: u64) {
        if high && !self.gate {
            // a rising edge (re)starts modes 1, 2, 3 and 5, and resumes 0 and 4
            match self.mode {
                1 | 2 | 3 | 5 => self.start = Some(now),
                _ if self.start.is_none() && !self.null_count && self.write_lsb.is_none() => {
                    self.start = Some(now)
                }
                _ => {}
            }
        } else if !high && self.gate && matches!(self.mode, 2 | 3) {
            self.start = None;
        }
        self.gate = high;
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Pit {
    ch: [Channel; 3],
    /// port 0x61 bit 1: the speaker's data
    speaker: bool,
}

impl Default for Pit {
    fn default() -> Self {
        Self::new()
    }
}

impl Pit {
    pub fn new() -> Pit {
        let mut ch: [Channel; 3] = Default::default();
        ch[0].gate = true;
        ch[1].gate = true;
        Pit { ch, speaker: false }
    }

    pub fn read(&mut self, port: u16, now: u64) -> u8 {
        match port {
            0x40..=0x42 => self.ch[(port - 0x40) as usize].read(now),
            _ => 0xff,
        }
    }

    pub fn write(&mut self, port: u16, v: u8, now: u64) {
        match port {
            0x40..=0x42 => self.ch[(port - 0x40) as usize].write(v, now),
            0x43 => {
                let sel = (v >> 6) as usize;
                if sel == 3 {
                    // read-back: bit 5 clear latches the count, bit 4 clear latches the status
                    for k in 0..3 {
                        if v & (2 << k) == 0 {
                            continue;
                        }
                        let c = &mut self.ch[k];
                        if v & 0x20 == 0 && c.latch.is_none() {
                            c.latch = Some(c.count(now));
                        }
                        if v & 0x10 == 0 && c.status.is_none() {
                            let out = c.out(now) as u8;
                            c.status = Some(
                                (out << 7)
                                    | ((c.null_count as u8) << 6)
                                    | (c.access << 4)
                                    | (c.mode << 1),
                            );
                        }
                    }
                    return;
                }
                let c = &mut self.ch[sel];
                let access = (v >> 4) & 3;
                if access == 0 {
                    // counter latch
                    if c.latch.is_none() {
                        c.latch = Some(c.count(now));
                        c.latch_msb_next = false;
                    }
                    return;
                }
                c.access = access;
                // modes 6 and 7 are 2 and 3
                c.mode = match (v >> 1) & 7 {
                    6 => 2,
                    7 => 3,
                    m => m,
                };
                c.start = None;
                c.write_lsb = None;
                c.read_msb_next = false;
                c.null_count = true;
            }
            _ => {}
        }
    }

    /// Port 0x61.
    pub fn read_port_b(&self, now: u64) -> u8 {
        // the refresh request toggles every 15 µs
        let refresh = ((now / 15_085) & 1) as u8;
        ((self.ch[2].out(now) as u8) << 5)
            | (refresh << 4)
            | ((self.speaker as u8) << 1)
            | self.ch[2].gate as u8
    }

    pub fn write_port_b(&mut self, v: u8, now: u64) {
        self.speaker = v & 2 != 0;
        self.ch[2].set_gate(v & 1 != 0, now);
    }

    /// Channel 0's output rose since this was last asked (the interrupt of ISA line 0).
    pub fn take_irq0(&mut self, now: u64) -> bool {
        let c = &mut self.ch[0];
        let e = c.edges(now);
        let new = e > c.edges_seen;
        c.edges_seen = e;
        new
    }

    /// When channel 0's output next rises (guest ns).
    pub fn next_irq0(&self, now: u64) -> Option<u64> {
        self.ch[0].next_edge(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn periodic_channel_0_interrupts() {
        let mut p = Pit::new();
        // channel 0, LSB then MSB, mode 2, 1193 ticks (about 1 ms)
        p.write(0x43, 0x34, 0);
        p.write(0x40, (1193 & 0xff) as u8, 0);
        p.write(0x40, (1193 >> 8) as u8, 0);
        assert!(!p.take_irq0(MS / 2));
        assert!(p.take_irq0(MS + MS / 10));
        assert!(!p.take_irq0(MS + MS / 5));
        let next = p.next_irq0(MS + MS / 5).unwrap();
        assert!((1_990_000..2_010_000).contains(&next), "{next}");
    }

    #[test]
    fn channel_2_one_shot_through_port_b() {
        let mut p = Pit::new();
        // gate on, speaker off; channel 2 mode 0, 0xffff
        p.write_port_b(0x01, 0);
        p.write(0x43, 0xb0, 0);
        p.write(0x42, 0xff, 0);
        p.write(0x42, 0xff, 0);
        assert_eq!(p.read_port_b(10 * MS) & 0x20, 0, "counting: OUT2 low");
        assert_ne!(
            p.read_port_b(60 * MS) & 0x20,
            0,
            "65535 ticks (55 ms) later: high"
        );
        // the count read while counting, latched
        p.write(0x43, 0x80, 10 * MS);
        let lo = p.read(0x42, 10 * MS) as u16;
        let hi = p.read(0x42, 10 * MS) as u16;
        let c = lo | (hi << 8);
        assert!((0xffff - 11_950..0xffff - 11_900).contains(&c), "{c:#x}");
    }
}
