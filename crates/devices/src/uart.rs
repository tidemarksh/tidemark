//! 16550A serial port.

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Uart {
    ier: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlm: u8,
    fcr: u8,
    rx: std::collections::VecDeque<u8>,
    thre_pending: bool,
    /// the byte at the head of `rx` was received with a break (a Magic SysRq request follows)
    #[serde(default)]
    break_at_head: bool,
    #[serde(skip)]
    pub out: Vec<u8>,
}

impl Uart {
    /// Take a saved state (Suspend), keeping what waits to go to the console.
    pub fn restore(&mut self, mut saved: Uart) {
        saved.out = std::mem::take(&mut self.out);
        *self = saved;
    }

    pub fn new() -> Uart {
        Uart {
            ier: 0,
            lcr: 0,
            mcr: 0,
            scr: 0,
            dll: 1,
            dlm: 0,
            fcr: 0,
            rx: Default::default(),
            thre_pending: false,
            break_at_head: false,
            out: Vec::new(),
        }
    }
    /// The registers and the line as they stand, for diagnosis.
    pub fn describe(&self) -> String {
        format!(
            "16550: ier {:#x} iir {:#x} thre pending {} lcr {:#x} mcr {:#x} fcr {:#x} rx {} line {}",
            self.ier,
            self.iir_cause(),
            self.thre_pending,
            self.lcr,
            self.mcr,
            self.fcr,
            self.rx.len(),
            self.irq()
        )
    }

    fn iir_cause(&self) -> u8 {
        if self.ier & 1 != 0 && !self.rx.is_empty() {
            return if self.fcr & 1 != 0 { 0x0c } else { 0x04 };
        }
        if self.ier & 2 != 0 && self.thre_pending {
            return 0x02;
        }
        0x01
    }
    /// the interrupt line: a pending cause, gated by OUT2 (as on PCs)
    pub fn irq(&self) -> bool {
        self.iir_cause() != 0x01 && self.mcr & 0x08 != 0
    }
    /// A break on the line, received before what comes next (Linux takes the next key as a Magic SysRq request).
    pub fn input_break(&mut self) {
        if self.rx.is_empty() {
            self.rx.push_back(0);
            self.break_at_head = true;
        }
    }
    pub fn push_input(&mut self, b: &[u8]) {
        self.rx.extend(b.iter().copied());
    }
    pub fn read(&mut self, off: u16) -> u8 {
        let dlab = self.lcr & 0x80 != 0;
        match off {
            0 if dlab => self.dll,
            0 => {
                self.break_at_head = false;
                self.rx.pop_front().unwrap_or(0)
            }
            1 if dlab => self.dlm,
            1 => self.ier,
            2 => {
                let c = self.iir_cause();
                if c == 0x02 {
                    self.thre_pending = false;
                }
                c | if self.fcr & 1 != 0 { 0xc0 } else { 0 }
            }
            3 => self.lcr,
            4 => self.mcr,
            // THR empty, transmitter empty, a break at the head (BI), data ready
            5 => 0x60 | ((self.break_at_head as u8) << 4) | (!self.rx.is_empty()) as u8,
            6 => {
                if self.mcr & 0x10 != 0 {
                    // loopback: DTR->DSR, RTS->CTS, OUT1->RI, OUT2->DCD
                    let m = self.mcr;
                    ((m & 0x02) << 3) | ((m & 0x01) << 5) | ((m & 0x04) << 4) | ((m & 0x08) << 4)
                } else {
                    0xb0 // CTS DSR DCD
                }
            }
            7 => self.scr,
            _ => 0xff,
        }
    }
    pub fn write(&mut self, off: u16, v: u8) {
        let dlab = self.lcr & 0x80 != 0;
        match off {
            0 if dlab => self.dll = v,
            0 => {
                if self.mcr & 0x10 != 0 {
                    self.rx.push_back(v);
                } else {
                    self.out.push(v);
                }
                // sent at once: the holding register is empty again
                self.thre_pending = true;
            }
            1 if dlab => self.dlm = v,
            1 => {
                let enable_thre = v & 2 != 0 && self.ier & 2 == 0;
                self.ier = v & 0x0f;
                if enable_thre {
                    self.thre_pending = true;
                }
            }
            2 => {
                self.fcr = v & 0xc9;
                if v & 2 != 0 {
                    self.rx.clear();
                }
            }
            3 => self.lcr = v,
            4 => self.mcr = v & 0x1f,
            7 => self.scr = v,
            _ => {}
        }
    }
}
