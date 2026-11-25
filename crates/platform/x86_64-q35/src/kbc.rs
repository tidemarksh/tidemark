//! The keyboard controller (8042, ports 0x60 and 0x64) with a PS/2 keyboard and mouse that answer the commands of
//! the firmware's and the operating system's drivers (reset, identify, enable). Keys from the user come as scan code
//! set 1 bytes ([`Kbc::key`]): what the guest reads with the controller's translation on, as OVMF, Linux and Windows
//! use it.
//!
//! The controller's output port also resets the machine (command 0xFE, or bit 0 of the output port).

use std::collections::VecDeque;

const STATUS_OBF: u8 = 1 << 0;
const STATUS_SYS: u8 = 1 << 2;
const STATUS_CMD: u8 = 1 << 3;
const STATUS_UNLOCKED: u8 = 1 << 4;
const STATUS_AUX: u8 = 1 << 5;
/// configuration byte: interrupts of the keyboard and the mouse, system flag, clocks disabled, translation
const CFG_KBD_INT: u8 = 1 << 0;
const CFG_AUX_INT: u8 = 1 << 1;
const CFG_SYS: u8 = 1 << 2;
const CFG_KBD_OFF: u8 = 1 << 4;
const CFG_AUX_OFF: u8 = 1 << 5;
const ACK: u8 = 0xfa;

/// What a write to the controller asks of the machine.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum KbcRequest {
    Reset,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Kbc {
    config: u8,
    status_cmd: bool,
    /// a controller command that takes a data byte
    pending_cmd: Option<u8>,
    /// a device command that takes a data byte (keyboard: 0xED, 0xF0, 0xF3; mouse: 0xE8, 0xF3)
    kbd_arg: Option<u8>,
    aux_arg: Option<u8>,
    /// the keyboard sends keys (enabled by its reset and 0xF4, stopped by 0xF5)
    scanning: bool,
    /// the mouse sends its motion (enabled by 0xF4; its reset and 0xF5 stop it)
    reporting: bool,
    /// bytes to read, and whether each is from the mouse
    out: VecDeque<(u8, bool)>,
    /// the interrupt lines (ISA 1 and 12)
    pub irq1: bool,
    pub irq12: bool,
}

impl Default for Kbc {
    fn default() -> Self {
        Self::new()
    }
}

impl Kbc {
    pub fn new() -> Kbc {
        Kbc {
            config: CFG_KBD_INT | CFG_SYS,
            status_cmd: false,
            pending_cmd: None,
            kbd_arg: None,
            aux_arg: None,
            scanning: true,
            reporting: false,
            out: VecDeque::new(),
            irq1: false,
            irq12: false,
        }
    }

    fn push(&mut self, b: u8, aux: bool) {
        self.out.push_back((b, aux));
        self.update_irq();
    }

    fn update_irq(&mut self) {
        let front = self.out.front().copied();
        self.irq1 = matches!(front, Some((_, false))) && self.config & CFG_KBD_INT != 0;
        self.irq12 = matches!(front, Some((_, true))) && self.config & CFG_AUX_INT != 0;
    }

    pub fn read(&mut self, port: u16) -> u8 {
        if port == 0x64 {
            let mut s = STATUS_UNLOCKED;
            if self.config & CFG_SYS != 0 {
                s |= STATUS_SYS;
            }
            if self.status_cmd {
                s |= STATUS_CMD;
            }
            if let Some(&(_, aux)) = self.out.front() {
                s |= STATUS_OBF | if aux { STATUS_AUX } else { 0 };
            }
            return s;
        }
        let v = self.out.pop_front().map_or(0, |(b, _)| b);
        self.update_irq();
        v
    }

    pub fn write(&mut self, port: u16, v: u8) -> Option<KbcRequest> {
        if port == 0x64 {
            self.status_cmd = true;
            return self.command(v);
        }
        self.status_cmd = false;
        if let Some(cmd) = self.pending_cmd.take() {
            match cmd {
                0x60 => {
                    self.config = v;
                    self.update_irq();
                }
                // write the output port: bit 0 low resets the processor
                0xd1 if v & 1 == 0 => return Some(KbcRequest::Reset),
                0xd1 => {}
                // the next byte goes to the mouse, or comes back as if from the keyboard or the mouse
                0xd2 => self.push(v, false),
                0xd3 => self.push(v, true),
                0xd4 => self.mouse(v),
                _ => {}
            }
            return None;
        }
        self.keyboard(v);
        None
    }

    fn command(&mut self, v: u8) -> Option<KbcRequest> {
        match v {
            0x20 => {
                let c = self.config;
                self.push(c, false);
            }
            0x60 | 0xd1 | 0xd2 | 0xd3 | 0xd4 => self.pending_cmd = Some(v),
            0xa7 => self.config |= CFG_AUX_OFF,
            0xa8 => self.config &= !CFG_AUX_OFF,
            // mouse interface test, controller self-test, keyboard interface test
            0xa9 => self.push(0x00, false),
            0xaa => {
                self.config |= CFG_SYS;
                self.push(0x55, false);
            }
            0xab => self.push(0x00, false),
            0xad => self.config |= CFG_KBD_OFF,
            0xae => self.config &= !CFG_KBD_OFF,
            // read the output port: A20 on, not in reset
            0xd0 => self.push(0x03, false),
            0xfe => return Some(KbcRequest::Reset),
            _ => {}
        }
        None
    }

    fn keyboard(&mut self, v: u8) {
        if self.kbd_arg.take().is_some() {
            // the argument of set LEDs, set scan code set, set typematic rate
            self.push(ACK, false);
            return;
        }
        match v {
            0xed | 0xf3 => {
                self.kbd_arg = Some(v);
                self.push(ACK, false);
            }
            0xf0 => {
                self.kbd_arg = Some(v);
                self.push(ACK, false);
            }
            // identify: an MF2 keyboard with translation
            0xf2 => {
                self.push(ACK, false);
                self.push(0xab, false);
                self.push(0x83, false);
            }
            // echo
            0xee => self.push(0xee, false),
            // reset: acknowledge, then the self-test passed
            0xff => {
                self.scanning = true;
                self.push(ACK, false);
                self.push(0xaa, false);
            }
            // enable, disable (and set defaults)
            0xf4 => {
                self.scanning = true;
                self.push(ACK, false);
            }
            0xf5 | 0xf6 => {
                self.scanning = v == 0xf6;
                self.push(ACK, false);
            }
            _ => self.push(ACK, false),
        }
    }

    /// The mouse moved by (dx, dy) (y grows downward, as on the screen) with these buttons (bit 0 left, 1 right,
    /// 2 middle): a standard three-byte packet, if the guest turned reporting on.
    pub fn mouse_move(&mut self, dx: i32, dy: i32, buttons: u32) {
        if !self.reporting || self.config & CFG_AUX_OFF != 0 || self.out.len() > 64 {
            return;
        }
        let (dx, dy) = (dx.clamp(-255, 255), (-dy).clamp(-255, 255));
        let head = 0x08 | (buttons as u8 & 7) | ((dx < 0) as u8) << 4 | ((dy < 0) as u8) << 5;
        self.push(head, true);
        self.push(dx as u8, true);
        self.push(dy as u8, true);
    }

    /// Bytes of a key from the user (scan code set 1). False: the guest has not read the last key yet, or the
    /// controller holds the keyboard's clock (its interface is off for a moment, as OVMF's driver does while it
    /// talks to the keyboard); the caller keeps this key and offers it again, as a real keyboard keeps keys in its own
    /// buffer. A key for a keyboard that does not scan (disabled with 0xF5) is dropped (true).
    pub fn key(&mut self, bytes: &[u8]) -> bool {
        if !self.scanning {
            return true;
        }
        if self.config & CFG_KBD_OFF != 0 || self.out.iter().any(|&(_, aux)| !aux) {
            return false;
        }
        for &b in bytes {
            self.push(b, false);
        }
        true
    }

    fn mouse(&mut self, v: u8) {
        if self.aux_arg.take().is_some() {
            self.push(ACK, true);
            return;
        }
        match v {
            0xe8 | 0xf3 => {
                self.aux_arg = Some(v);
                self.push(ACK, true);
            }
            // identify: a standard mouse
            0xf2 => {
                self.push(ACK, true);
                self.push(0x00, true);
            }
            // status: nothing pressed, 100 samples per second
            0xe9 => {
                self.push(ACK, true);
                self.push(0x00, true);
                self.push(0x02, true);
                self.push(100, true);
            }
            0xff => {
                self.reporting = false;
                self.push(ACK, true);
                self.push(0xaa, true);
                self.push(0x00, true);
            }
            0xf4..=0xf6 => {
                self.reporting = v == 0xf4;
                self.push(ACK, true);
            }
            _ => self.push(ACK, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(k: &mut Kbc) -> Vec<u8> {
        let mut out = Vec::new();
        while k.read(0x64) & STATUS_OBF != 0 {
            out.push(k.read(0x60));
        }
        out
    }

    /// The mouse is silent until the driver turns reporting on; then motion comes as standard 3-byte packets (y up).
    #[test]
    fn the_mouse_reports_motion_once_enabled() {
        let mut k = Kbc::new();
        k.mouse_move(5, 5, 0);
        assert!(read_all(&mut k).is_empty());
        k.write(0x64, 0xd4);
        k.write(0x60, 0xf4);
        assert_eq!(read_all(&mut k), [ACK]);
        k.mouse_move(10, -3, 1);
        assert_eq!(read_all(&mut k), [0x09, 10, 3]);
        k.mouse_move(-2, 4, 0);
        assert_eq!(read_all(&mut k), [0x08 | 0x10 | 0x20, 0xfe, 0xfc]);
    }

    /// A key waits while the guest has not read the last one, or holds the keyboard's clock.
    #[test]
    fn keys_wait_for_the_guest() {
        let mut k = Kbc::new();
        assert!(k.key(&[0x1e]));
        assert!(!k.key(&[0x9e]), "the last key is unread");
        assert_eq!(read_all(&mut k), [0x1e]);
        k.write(0x64, 0xad);
        assert!(!k.key(&[0x9e]), "the keyboard is held");
        k.write(0x64, 0xae);
        assert!(k.key(&[0x9e]));
    }

    #[test]
    fn self_test_and_keyboard_reset() {
        let mut k = Kbc::new();
        k.write(0x64, 0xaa);
        assert_eq!(k.read(0x64) & STATUS_OBF, STATUS_OBF);
        assert_eq!(k.read(0x60), 0x55);
        k.write(0x60, 0xff);
        assert!(k.irq1);
        assert_eq!((k.read(0x60), k.read(0x60)), (0xfa, 0xaa));
        assert!(!k.irq1);
        // the mouse through 0xD4
        k.write(0x64, 0xd4);
        k.write(0x60, 0xf2);
        assert_eq!(k.read(0x64) & STATUS_AUX, STATUS_AUX);
        assert_eq!((k.read(0x60), k.read(0x60)), (0xfa, 0x00));
        assert_eq!(k.write(0x64, 0xfe), Some(KbcRequest::Reset));
    }
}
