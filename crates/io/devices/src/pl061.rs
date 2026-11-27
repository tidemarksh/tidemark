//! The GPIO controller (PL061, the PrimeCell General Purpose Input/Output: DDI 0190) of QEMU's virt machine, whose
//! line 3 is the power button (the device tree's `gpio-keys`, KEY_POWER): a press holds the line high for 100 ms, as
//! QEMU's `gpio-key` does, so a driver that reads the line after its debounce sees the key down.

/// The power button's line.
pub const POWER_LINE: u32 = 3;
/// How long a press holds the line (ns).
pub const PRESS_NS: u64 = 100_000_000;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Pl061 {
    /// the input lines' levels
    input: u8,
    /// the levels driven on lines set as outputs
    output: u8,
    dir: u8,
    /// interrupt sense (1: level), both edges, event (1: rising edge or high level), enable
    is: u8,
    ibe: u8,
    iev: u8,
    ie: u8,
    /// edges latched
    ris: u8,
    afsel: u8,
    /// when the power button's press ends (machine ns), while it is held
    release_at: Option<u64>,
}

impl Pl061 {
    fn level(&self) -> u8 {
        (self.input & !self.dir) | (self.output & self.dir)
    }

    /// The raw interrupt status: latched edges, and lines at their level for level-sensitive ones.
    fn raw(&self) -> u8 {
        let lv = self.level();
        let high_level = self.is & self.iev & lv;
        let low_level = self.is & !self.iev & !lv;
        self.ris | high_level | low_level
    }

    pub fn irq(&self) -> bool {
        self.raw() & self.ie != 0
    }

    /// An input line changed: edges are latched for the lines that look for them.
    fn set_input(&mut self, line: u32, high: bool) {
        let bit = 1u8 << line;
        let was = self.input & bit != 0;
        if was == high {
            return;
        }
        if high {
            self.input |= bit;
        } else {
            self.input &= !bit;
        }
        let edge = bit & !self.is;
        let wanted = self.ibe & edge != 0 || (self.iev & edge != 0) == high;
        if edge != 0 && wanted {
            self.ris |= bit;
        }
    }

    /// The power button pressed at machine time `now`.
    pub fn press_power(&mut self, now: u64) {
        self.set_input(POWER_LINE, true);
        self.release_at = Some(now + PRESS_NS);
    }

    /// Time passed: a held press ends when its time comes.
    pub fn tick(&mut self, now: u64) {
        if self.release_at.is_some_and(|t| now >= t) {
            self.release_at = None;
            self.set_input(POWER_LINE, false);
        }
    }

    pub fn read(&mut self, off: u64) -> u64 {
        let id = [0x61u8, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];
        (match off {
            // data: the address bits 9..2 mask the lines read
            0x000..=0x3fc => self.level() & ((off >> 2) as u8),
            0x400 => self.dir,
            0x404 => self.is,
            0x408 => self.ibe,
            0x40c => self.iev,
            0x410 => self.ie,
            0x414 => self.raw(),
            0x418 => self.raw() & self.ie,
            0x420 => self.afsel,
            0xfe0..=0xffc => id[((off - 0xfe0) / 4) as usize],
            _ => 0,
        }) as u64
    }

    pub fn write(&mut self, off: u64, v: u64) {
        let v = v as u8;
        match off {
            0x000..=0x3fc => {
                let mask = (off >> 2) as u8 & self.dir;
                self.output = (self.output & !mask) | (v & mask);
            }
            0x400 => self.dir = v,
            0x404 => self.is = v,
            0x408 => self.ibe = v,
            0x40c => self.iev = v,
            0x410 => self.ie = v,
            0x41c => self.ris &= !v,
            0x420 => self.afsel = v,
            _ => {}
        }
    }
}
