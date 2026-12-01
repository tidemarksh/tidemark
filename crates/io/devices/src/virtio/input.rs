//! The virtio input devices (virtio 1.2, 5.8, virtio-input). The tablet: an absolute pointer with three buttons and a
//! wheel, as QEMU's `virtio-tablet-pci`. The page's pointer is in screen pixels; the tablet reports it in 0..32767 on
//! each axis, so the guest's cursor is where the user's is, with no capture. The keyboard, as QEMU's
//! `virtio-keyboard-pci`, for a machine without a PS/2 keyboard (the AArch64 one): the page's keys come as the PS/2
//! keyboard's scan codes (set 1) and go to the guest as Linux's key codes.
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
const EV_REP: u16 = 0x14;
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

/// Which input device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputKind {
    #[default]
    Tablet,
    Keyboard,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioInput {
    t: Transport,
    select: u8,
    subsel: u8,
    waiting: VecDeque<[u8; 8]>,
    buttons: u32,
    /// (not in a saved state: what the device is belongs to the machine it is restored onto, `restore`)
    #[serde(skip)]
    kind: InputKind,
}

/// The tablet (the x86-64 Q35 machine's name for its input device).
pub type VirtioTablet = VirtioInput;

impl VirtioInput {
    /// Take a saved state onto this device (the AArch64 machine's tablet or keyboard): what kind of device it is
    /// stays this one's.
    pub fn restore(&mut self, saved: VirtioInput) {
        let kind = self.kind;
        *self = saved;
        self.kind = kind;
    }

    /// The tablet.
    pub fn new(bar: u64) -> VirtioInput {
        Self::of(InputKind::Tablet, bar)
    }

    /// The keyboard.
    pub fn keyboard(bar: u64) -> VirtioInput {
        Self::of(InputKind::Keyboard, bar)
    }

    fn of(kind: InputKind, bar: u64) -> VirtioInput {
        VirtioInput {
            t: Transport::new(18, 0x09, 0x80, bar, 0, 2, 3),
            select: 0,
            subsel: 0,
            waiting: VecDeque::new(),
            buttons: 0,
            kind,
        }
    }

    pub fn kind(&self) -> InputKind {
        self.kind
    }

    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    /// The INTA pin's level (see `Transport::intx`).
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    /// The queues as they stand (see `Transport::describe`).
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.t.describe(mem)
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
        let keyboard = self.kind == InputKind::Keyboard;
        let data: Vec<u8> = match (self.select, self.subsel) {
            (CFG_ID_NAME, _) if keyboard => b"Tidemark keyboard".to_vec(),
            (CFG_ID_NAME, _) => b"Tidemark tablet".to_vec(),
            (CFG_ID_DEVIDS, _) if keyboard => [0x06u16, 0x0627, 0x0001, 0x0001]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
            // every key a scan code of set 1 names, and the guest's own key repeat
            (CFG_EV_BITS, t) if keyboard && t == EV_KEY as u8 => {
                bitmap(&(1..=127).collect::<Vec<u16>>())
            }
            (CFG_EV_BITS, t) if keyboard && t == EV_REP as u8 => vec![0],
            (CFG_EV_BITS, _) if keyboard => Vec::new(),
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

    /// A key of the keyboard: its scan code set 1 bytes (as the page sends them for the PS/2 keyboard), to Linux's
    /// key codes. A key while the driver does not run is dropped.
    pub fn key(&mut self, bytes: &[u8], mem: &PhysMem, lapic: &mut dyn Msi) {
        let (code, down) = match bytes {
            // Pause: its whole sequence on the press, nothing on the release
            [0xe1, 0x1d, ..] => {
                self.push(EV_KEY, KEY_PAUSE, 1);
                self.push(EV_SYN, 0, 0);
                self.push(EV_KEY, KEY_PAUSE, 0);
                self.push(EV_SYN, 0, 0);
                self.flush(mem, lapic);
                return;
            }
            [0xe0, b, ..] => match extended(b & 0x7f) {
                Some(code) => (code, b & 0x80 == 0),
                None => return,
            },
            [b, ..] => match basic(b & 0x7f) {
                Some(code) => (code, b & 0x80 == 0),
                None => return,
            },
            [] => return,
        };
        self.push(EV_KEY, code, down as u32);
        self.push(EV_SYN, 0, 0);
        self.flush(mem, lapic);
    }

    /// The power key (KEY_POWER), pressed and released: how a machine without a power button of its own tells the
    /// guest that its user pressed one.
    pub fn power_key(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        for down in [1, 0] {
            self.push(EV_KEY, KEY_POWER, down);
            self.push(EV_SYN, 0, 0);
        }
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

const KEY_PAUSE: u16 = 119;
const KEY_POWER: u16 = 116;

/// Linux's key code for a scan code of set 1 without a prefix: the same number for the keys of the PC keyboard (1 to
/// 88), the Japanese and Brazilian keys apart.
fn basic(b: u8) -> Option<u16> {
    match b {
        0x01..=0x58 => Some(b as u16),
        // KEY_RO, KEY_HENKAN, KEY_MUHENKAN, KEY_YEN
        0x73 => Some(89),
        0x79 => Some(92),
        0x7b => Some(94),
        0x7d => Some(124),
        _ => None,
    }
}

/// Linux's key code for a scan code of set 1 after 0xE0. (Print Screen's fake shifts, E0 2A and E0 36, are dropped.)
fn extended(b: u8) -> Option<u16> {
    Some(match b {
        0x1c => 96,  // KEY_KPENTER
        0x1d => 97,  // KEY_RIGHTCTRL
        0x35 => 98,  // KEY_KPSLASH
        0x37 => 99,  // KEY_SYSRQ
        0x38 => 100, // KEY_RIGHTALT
        0x47 => 102, // KEY_HOME
        0x48 => 103, // KEY_UP
        0x49 => 104, // KEY_PAGEUP
        0x4b => 105, // KEY_LEFT
        0x4d => 106, // KEY_RIGHT
        0x4f => 107, // KEY_END
        0x50 => 108, // KEY_DOWN
        0x51 => 109, // KEY_PAGEDOWN
        0x52 => 110, // KEY_INSERT
        0x53 => 111, // KEY_DELETE
        0x5b => 125, // KEY_LEFTMETA
        0x5c => 126, // KEY_RIGHTMETA
        0x5d => 127, // KEY_COMPOSE
        _ => return None,
    })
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

    /// The keyboard: its name and keys in the configuration, scan codes of set 1 in, Linux's key codes out.
    #[test]
    fn the_keyboard_turns_scan_codes_into_key_codes() {
        let mem = PhysMem::flat(1 << 20);
        let mut k = VirtioInput::keyboard(BAR);
        k.cfg_write(0x04, 2, 0x06);
        let wr = |k: &mut VirtioInput, off: u64, size: u32, v: u64| {
            assert!(k.mmio_write(BAR + off, size, v, &mem, &mut NoMsi))
        };
        wr(&mut k, 0x2000, 1, CFG_EV_BITS as u64);
        wr(&mut k, 0x2001, 1, EV_KEY as u64);
        assert_eq!(
            k.mmio_read(BAR + 0x2008 + 30 / 8, 1).unwrap() >> (30 % 8) & 1,
            1,
            "KEY_A"
        );
        wr(&mut k, 0x2001, 1, EV_ABS as u64);
        assert_eq!(k.mmio_read(BAR + 0x2002, 1), Some(0), "no axes");
        // the driver: features, the event queue with 8-byte buffers, DRIVER_OK
        wr(&mut k, 0x14, 1, 1 | 2);
        wr(&mut k, 0x08, 4, 1);
        wr(&mut k, 0x0c, 4, 1);
        wr(&mut k, 0x14, 1, 1 | 2 | 8);
        wr(&mut k, 0x16, 2, 0);
        wr(&mut k, 0x18, 2, 8);
        for (off, a) in [(0x20u64, 0x1_0000u64), (0x28, 0x1_1000), (0x30, 0x1_2000)] {
            wr(&mut k, off, 4, a);
        }
        wr(&mut k, 0x1c, 2, 1);
        wr(&mut k, 0x14, 1, 1 | 2 | 8 | 4);
        for n in 0..8u64 {
            let mut d = [0u8; 16];
            d[..8].copy_from_slice(&(0x2_0000 + 8 * n).to_le_bytes());
            d[8..12].copy_from_slice(&8u32.to_le_bytes());
            d[12..14].copy_from_slice(&2u16.to_le_bytes());
            mem.write(0x1_0000 + 16 * n, &d).unwrap();
            mem.write(0x1_1004 + 2 * n, &(n as u16).to_le_bytes())
                .unwrap();
        }
        mem.write(0x1_1002, &8u16.to_le_bytes()).unwrap();
        // A down, then Up (E0 48) up
        k.key(&[0x1e], &mem, &mut NoMsi);
        k.key(&[0xe0, 0xc8], &mem, &mut NoMsi);
        let mut e = [0u8; 32];
        mem.read(0x2_0000, &mut e).unwrap();
        assert_eq!(&e[0..8], &[1, 0, 30, 0, 1, 0, 0, 0], "KEY_A down");
        assert_eq!(&e[8..16], &[0; 8], "SYN_REPORT");
        assert_eq!(&e[16..24], &[1, 0, 103, 0, 0, 0, 0, 0], "KEY_UP up");
    }
}
