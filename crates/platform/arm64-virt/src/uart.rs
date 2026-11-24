//! The serial port (PL011, the PrimeCell UART: DDI 0183) and the real-time clock (PL031: DDI 0224): what Linux's
//! `amba-pl011` and `rtc-pl031` drivers use.

use std::collections::VecDeque;

/// The PrimeCell identification registers (0xfe0..0xffc): the peripheral's part number and the cell's ID.
fn primecell_id(off: u64, part: [u8; 4]) -> Option<u64> {
    let cell = [0x0d, 0xf0, 0x05, 0xb1];
    match off {
        0xfe0..=0xfec => Some(part[((off - 0xfe0) / 4) as usize] as u64),
        0xff0..=0xffc => Some(cell[((off - 0xff0) / 4) as usize] as u64),
        _ => None,
    }
}

/// The PL011. Characters are sent at once (the transmit FIFO is always empty); received ones wait in `rx`, with
/// the data register's flags (a break).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Pl011 {
    /// what the guest sent, for whoever shows it (not state: taken by the host)
    #[serde(skip)]
    pub out: Vec<u8>,
    rx: VecDeque<u16>,
    cr: u32,
    lcr_h: u32,
    ibrd: u32,
    fbrd: u32,
    ifls: u32,
    imsc: u32,
    /// bytes the guest sent and received in all, for diagnosis
    pub sent: u64,
    pub received: u64,
}

const RX_INT: u32 = 1 << 4;
const TX_INT: u32 = 1 << 5;
const RT_INT: u32 = 1 << 6;

impl Pl011 {
    pub fn input(&mut self, bytes: &[u8]) {
        self.rx.extend(bytes.iter().map(|b| *b as u16));
    }

    /// A break on the line (DR's BE flag with a zero character): Linux's console takes the next character as a
    /// Magic SysRq key.
    pub fn input_break(&mut self) {
        self.rx.push_back(1 << 10);
    }

    /// The raw interrupt status: transmit always (its FIFO is empty), receive and receive timeout while a
    /// character waits.
    fn ris(&self) -> u32 {
        let mut r = TX_INT;
        if !self.rx.is_empty() {
            r |= RX_INT | RT_INT;
        }
        r
    }

    /// The port as it stands, for diagnosis.
    pub fn describe(&self) -> String {
        format!(
            "pl011: sent {} received {} waiting out {} in {}; cr {:#x} imsc {:#x} ris {:#x}",
            self.sent,
            self.received,
            self.out.len(),
            self.rx.len(),
            self.cr,
            self.imsc,
            self.ris()
        )
    }

    pub fn irq(&self) -> bool {
        self.ris() & self.imsc != 0
    }

    pub fn read(&mut self, off: u64) -> u64 {
        if let Some(id) = primecell_id(off, [0x11, 0x10, 0x14, 0x00]) {
            return id;
        }
        (match off {
            0x00 => match self.rx.pop_front() {
                Some(b) => {
                    self.received += 1;
                    b as u32
                }
                None => 0,
            },
            0x04 => 0,
            // TXFE; RXFE when nothing waits
            0x18 => (1 << 7) | if self.rx.is_empty() { 1 << 4 } else { 0 },
            0x24 => self.ibrd,
            0x28 => self.fbrd,
            0x2c => self.lcr_h,
            0x30 => self.cr,
            0x34 => self.ifls,
            0x38 => self.imsc,
            0x3c => self.ris(),
            0x40 => self.ris() & self.imsc,
            _ => 0,
        }) as u64
    }

    pub fn write(&mut self, off: u64, v: u64) {
        let v = v as u32;
        match off {
            0x00 => {
                self.out.push(v as u8);
                self.sent += 1;
            }
            0x24 => self.ibrd = v & 0xffff,
            0x28 => self.fbrd = v & 0x3f,
            0x2c => self.lcr_h = v & 0xff,
            0x30 => self.cr = v & 0xffff,
            0x34 => self.ifls = v & 0x3f,
            0x38 => self.imsc = v & 0x7ff,
            // ICR, DMACR, ECR: nothing latched here
            _ => {}
        }
    }
}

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
