//! The PL031, the PrimeCell real-time clock (DDI 0224): what Linux's `rtc-pl031` driver uses.

use crate::pl011::primecell_id;

/// The PL031: seconds since the epoch, from the host's clock at the machine's start.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Pl031 {
    /// the seconds the counter showed at the machine's start, plus what the guest loaded since
    pub base: u64,
    mr: u32,
    cr: u32,
    imsc: u32,
}

impl Pl031 {
    pub fn new(epoch_secs: u64) -> Pl031 {
        Pl031 {
            base: epoch_secs,
            mr: 0,
            cr: 1,
            imsc: 0,
        }
    }

    /// `elapsed`: the machine's seconds since its start.
    pub fn read(&mut self, off: u64, elapsed: u64) -> u64 {
        if let Some(id) = primecell_id(off, [0x31, 0x10, 0x04, 0x00]) {
            return id;
        }
        (match off {
            0x00 => (self.base + elapsed) as u32,
            0x04 => self.mr,
            0x08 => (self.base + elapsed) as u32,
            0x0c => self.cr,
            0x10 => self.imsc,
            _ => 0,
        }) as u64
    }

    pub fn write(&mut self, off: u64, v: u64, elapsed: u64) {
        match off {
            0x04 => self.mr = v as u32,
            0x08 => self.base = (v as u32 as u64).wrapping_sub(elapsed),
            0x0c => self.cr = v as u32 & 1,
            0x10 => self.imsc = v as u32 & 1,
            _ => {}
        }
    }
}
