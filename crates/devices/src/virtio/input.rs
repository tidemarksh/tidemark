//! The virtio tablet (virtio 1.2, 5.8, virtio-input): an absolute pointer with three buttons and a wheel, as QEMU's
//! `virtio-tablet-pci`. The page's pointer is in screen pixels; the tablet reports it in
//! 0..32767 on each axis, so the guest's cursor is where the user's is, with no capture.
//!
//! Events go into the buffers the driver made available in the event queue (0); while there are none, a few wait,
//! the rest are dropped. The status queue (1, LEDs) is taken and ignored.

use std::collections::VecDeque;

use super::{Event, Transport};
use crate::Msi;
use tm_memory::PhysMem;

const EVENTQ: usize = 0;
const STATUSQ: usize = 1;
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const REL_WHEEL: u16 = 0x08;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
pub const ABS_MAX: u32 = 32767;
/// The most events kept waiting for buffers.
const WAITING: usize = 256;

// the configuration's selectors
const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioTablet {
    t: Transport,
    select: u8,
    subsel: u8,
    waiting: VecDeque<[u8; 8]>,
    buttons: u32,
}

impl VirtioTablet {
    pub fn new(bar: u64) -> VirtioTablet {
        VirtioTablet {
            t: Transport::new(18, 0x09, 0x80, bar, 0, 2, 3),
            select: 0,
            subsel: 0,
            waiting: VecDeque::new(),
            buttons: 0,
        }
    }

    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    /// The INTA pin's level (see `Transport::intx`).
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        self.t.cfg_write(reg, size, v)
    }

    /// The guest's driver is running: events reach it.
    pub fn in_use(&self) -> bool {
        self.t.ready(EVENTQ)
    }

    /// The configuration space: select, subsel, size, 5 reserved, 128 bytes of data.
    fn devcfg(&self) -> [u8; 136] {
        let mut c = [0u8; 136];
        c[0] = self.select;
        c[1] = self.subsel;
        let data: Vec<u8> = match (self.select, self.subsel) {
            (CFG_ID_NAME, _) => b"Tidemark tablet".to_vec(),
            (CFG_ID_SERIAL, _) => b"0".to_vec(),
            // bus virtual, vendor and product of QEMU's tablet
            (CFG_ID_DEVIDS, _) => [0x06u16, 0x0627, 0x0001, 0x0001]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
            (CFG_PROP_BITS, _) => Vec::new(),
            (CFG_EV_BITS, t) if t == EV_KEY as u8 => bitmap(&[BTN_LEFT, BTN_RIGHT, BTN_MIDDLE]),
            (CFG_EV_BITS, t) if t == EV_REL as u8 => bitmap(&[REL_WHEEL]),
            (CFG_EV_BITS, t) if t == EV_ABS as u8 => bitmap(&[ABS_X, ABS_Y]),
            (CFG_ABS_INFO, a) if a == ABS_X as u8 || a == ABS_Y as u8 => [0u32, ABS_MAX, 0, 0, 0]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
            _ => Vec::new(),
        };
        c[2] = data.len() as u8;
        c[8..8 + data.len()].copy_from_slice(&data);
        c
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access was the tablet's. (The configuration's selectors are its only writable fields.)
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        if let Some(off) = self.t.devcfg_offset(pa) {
            match off {
                0 => {
                    self.select = v as u8;
                    if size >= 2 {
                        self.subsel = (v >> 8) as u8;
                    }
                }
                1 => self.subsel = v as u8,
                _ => {}
            }
            return true;
        }
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) if q as usize == EVENTQ => {
                self.flush(mem, lapic);
                true
            }
            Some(Event::Notify(_)) => {
                // the status queue (LEDs): taken, nothing to do
                while let Some(head) = self.t.pop(mem, STATUSQ) {
                    self.t.push_used(mem, STATUSQ, head, 0);
                }
                true
            }
            Some(Event::Reset) => {
                self.waiting.clear();
                true
            }
            Some(Event::None) => true,
        }
    }

    /// The pointer at (x, y) on a screen of (`width`, `height`), with these buttons (bit 0 left, 1 right, 2 middle).
    pub fn pointer(
        &mut self,
        x: u32,
        y: u32,
        (width, height): (u32, u32),
        buttons: u32,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) {
        let scale = |v: u32, n: u32| {
            (v.min(n.saturating_sub(1)) as u64 * ABS_MAX as u64 / n.saturating_sub(1).max(1) as u64)
                as u32
        };
        self.push(EV_ABS, ABS_X, scale(x, width));
        self.push(EV_ABS, ABS_Y, scale(y, height));
        for (bit, code) in [(1, BTN_LEFT), (2, BTN_RIGHT), (4, BTN_MIDDLE)] {
            if (buttons ^ self.buttons) & bit != 0 {
                self.push(EV_KEY, code, (buttons & bit != 0) as u32);
            }
        }
        self.buttons = buttons;
        self.push(EV_SYN, 0, 0);
        self.flush(mem, lapic);
    }

    /// The wheel turned `steps` (positive: away from the user).
    pub fn wheel(&mut self, steps: i32, mem: &PhysMem, lapic: &mut dyn Msi) {
        self.push(EV_REL, REL_WHEEL, steps as u32);
        self.push(EV_SYN, 0, 0);
        self.flush(mem, lapic);
    }

    fn push(&mut self, kind: u16, code: u16, value: u32) {
        if !self.t.driver_ok() || self.waiting.len() >= WAITING {
            return;
        }
        let mut e = [0u8; 8];
        e[0..2].copy_from_slice(&kind.to_le_bytes());
        e[2..4].copy_from_slice(&code.to_le_bytes());
        e[4..8].copy_from_slice(&value.to_le_bytes());
        self.waiting.push_back(e);
    }

    /// Put waiting events into the buffers the driver made available.
    fn flush(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(&e) = self.waiting.front() {
            let Some(head) = self.t.pop(mem, EVENTQ) else {
                break;
            };
            let chain = self.t.chain(mem, EVENTQ, head);
            let written = match chain.iter().find(|&&(_, l, w)| w && l >= 8) {
                Some(&(a, _, _)) => {
                    let _ = mem.write(a, &e);
                    8
                }
                None => 0,
            };
            self.t.push_used(mem, EVENTQ, head, written);
            self.waiting.pop_front();
            any = true;
        }
        if any && self.t.wants_interrupt(mem, EVENTQ) {
            self.t.interrupt(EVENTQ, lapic);
        }
    }
}

/// A bitmap with these bits set, as long as its highest byte.
fn bitmap(bits: &[u16]) -> Vec<u8> {
    let top = bits.iter().max().map_or(0, |&b| b as usize / 8 + 1);
    let mut m = vec![0u8; top];
    for &b in bits {
        m[b as usize / 8] |= 1 << (b % 8);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoMsi;
    impl Msi for NoMsi {
        fn msi(&mut self, _: u32, _: u32) {}
    }

    const BAR: u64 = 0xc000_0000;

    #[test]
    fn a_driver_reads_the_axes_and_gets_events() {
        let mem = PhysMem::flat(1 << 20);
        let mut t = VirtioTablet::new(BAR);
        t.cfg_write(0x04, 2, 0x06);
        let wr = |t: &mut VirtioTablet, off: u64, size: u32, v: u64| {
            assert!(t.mmio_write(BAR + off, size, v, &mem, &mut NoMsi))
        };
        // the axes' range, and the buttons
        wr(&mut t, 0x2000, 1, CFG_ABS_INFO as u64);
        wr(&mut t, 0x2001, 1, ABS_X as u64);
        assert_eq!(t.mmio_read(BAR + 0x2002, 1), Some(20));
        assert_eq!(t.mmio_read(BAR + 0x200c, 4), Some(ABS_MAX as u64));
        wr(&mut t, 0x2000, 1, CFG_EV_BITS as u64);
        wr(&mut t, 0x2001, 1, EV_KEY as u64);
        assert_eq!(
            t.mmio_read(BAR + 0x2008 + 0x110 / 8, 1),
            Some(0x07),
            "left, right, middle"
        );
        // set up: features, the event queue with one 8-byte buffer per descriptor, DRIVER_OK
        wr(&mut t, 0x14, 1, 1 | 2);
        wr(&mut t, 0x08, 4, 1);
        wr(&mut t, 0x0c, 4, 1);
        wr(&mut t, 0x14, 1, 1 | 2 | 8);
        wr(&mut t, 0x16, 2, 0);
        wr(&mut t, 0x18, 2, 8);
        for (off, a) in [(0x20u64, 0x1_0000u64), (0x28, 0x1_1000), (0x30, 0x1_2000)] {
            wr(&mut t, off, 4, a);
        }
        wr(&mut t, 0x1c, 2, 1);
        wr(&mut t, 0x14, 1, 1 | 2 | 8 | 4);
        assert!(t.in_use());
        for k in 0..8u64 {
            let mut d = [0u8; 16];
            d[..8].copy_from_slice(&(0x2_0000 + 8 * k).to_le_bytes());
            d[8..12].copy_from_slice(&8u32.to_le_bytes());
            d[12..14].copy_from_slice(&2u16.to_le_bytes());
            mem.write(0x1_0000 + 16 * k, &d).unwrap();
            mem.write(0x1_1004 + 2 * k, &(k as u16).to_le_bytes())
                .unwrap();
        }
        mem.write(0x1_1002, &8u16.to_le_bytes()).unwrap();
        // the pointer in the middle of a 1001-pixel-wide screen, the left button down
        t.pointer(500, 0, (1001, 768), 1, &mem, &mut NoMsi);
        let mut e = [0u8; 32];
        mem.read(0x2_0000, &mut e).unwrap();
        assert_eq!(&e[0..8], &[3, 0, 0, 0, 0xff, 0x3f, 0, 0], "ABS_X 16383");
        assert_eq!(&e[16..24], &[1, 0, 0x10, 1, 1, 0, 0, 0], "BTN_LEFT down");
        assert_eq!(&e[24..32], &[0; 8], "SYN_REPORT");
    }
}
