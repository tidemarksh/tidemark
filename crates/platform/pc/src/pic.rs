//! The two 8259A interrupt controllers of a PC (master at 0x20, slave at 0xA0, cascaded on the master's line 2),
//! and the edge/level control registers (ELCR, 0x4D0 and 0x4D1). Written from Intel's 8259A data sheet.
//!
//! In a machine with an I/O APIC they matter while the firmware runs in real mode and until the operating system
//! switches to the APICs (it masks them); the interrupt they present reaches the first processor through its local
//! APIC's LINT0, programmed as ExtINT.

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct Chip {
    irr: u8,
    isr: u8,
    imr: u8,
    /// the current level of each input line
    lines: u8,
    /// level-triggered inputs (ELCR)
    elcr: u8,
    /// which ELCR bits can be set (the master's lines 0, 1 and 2 are always edge-triggered)
    elcr_mask: u8,
    vector_base: u8,
    /// initialization: the next data write is ICW2, ICW3 or ICW4 (0: not initializing)
    init_step: u8,
    needs_icw4: bool,
    single: bool,
    auto_eoi: bool,
    /// OCW3: the command port reads the ISR instead of the IRR; poll mode
    read_isr: bool,
    poll: bool,
    special_mask: bool,
}

impl Chip {
    fn new(elcr_mask: u8) -> Chip {
        Chip {
            elcr_mask,
            ..Default::default()
        }
    }

    /// The highest-priority request that may interrupt now (fully nested mode: line 0 highest), if any.
    fn pending(&self) -> Option<u8> {
        let req = self.irr & !self.imr;
        if req == 0 {
            return None;
        }
        let irq = req.trailing_zeros() as u8;
        // a request is serviced only above every line in service (the special mask mode lifts that for masked ones)
        let in_service = if self.special_mask {
            self.isr & !self.imr
        } else {
            self.isr
        };
        if in_service != 0 && in_service.trailing_zeros() as u8 <= irq {
            return None;
        }
        Some(irq)
    }

    fn set_line(&mut self, irq: u8, level: bool) {
        let bit = 1 << irq;
        if self.elcr & bit != 0 {
            if level {
                self.irr |= bit;
            } else {
                self.irr &= !bit;
            }
        } else if level && self.lines & bit == 0 {
            // a rising edge
            self.irr |= bit;
        }
        if level {
            self.lines |= bit;
        } else {
            self.lines &= !bit;
        }
    }

    /// The processor acknowledges line `irq`.
    fn ack(&mut self, irq: u8) {
        let bit = 1 << irq;
        if !self.auto_eoi {
            self.isr |= bit;
        }
        // (an edge-triggered request is consumed; a level-triggered one stays while its line is high)
        if self.elcr & bit == 0 || self.lines & bit == 0 {
            self.irr &= !bit;
        }
    }

    fn write_command(&mut self, v: u8) {
        if v & 0x10 != 0 {
            // ICW1
            self.init_step = 2;
            self.needs_icw4 = v & 1 != 0;
            self.single = v & 2 != 0;
            self.imr = 0;
            self.isr = 0;
            self.irr &= self.elcr & self.lines;
            self.read_isr = false;
            self.poll = false;
            self.special_mask = false;
            self.auto_eoi = false;
        } else if v & 0x08 != 0 {
            // OCW3
            if v & 0x02 != 0 {
                self.read_isr = v & 1 != 0;
            }
            self.poll = v & 0x04 != 0;
            if v & 0x40 != 0 {
                self.special_mask = v & 0x20 != 0;
            }
        } else {
            // OCW2: end of interrupt (rotation is not modelled: priorities stay fixed)
            match v >> 5 {
                // non-specific EOI (and rotate on it): the highest priority line in service
                0b001 | 0b101 => {
                    if self.isr != 0 {
                        self.isr &= !(1 << self.isr.trailing_zeros());
                    }
                }
                // specific EOI (and rotate on it)
                0b011 | 0b111 => self.isr &= !(1 << (v & 7)),
                _ => {}
            }
        }
    }

    fn write_data(&mut self, v: u8) {
        match self.init_step {
            2 => {
                self.vector_base = v & 0xf8;
                self.init_step = if !self.single {
                    3
                } else if self.needs_icw4 {
                    4
                } else {
                    0
                };
            }
            3 => self.init_step = if self.needs_icw4 { 4 } else { 0 },
            4 => {
                self.auto_eoi = v & 2 != 0;
                self.init_step = 0;
            }
            _ => self.imr = v,
        }
    }
}

/// The two controllers. The machine raises and lowers the ISA lines (0 to 15) and asks for the interrupt the
/// controllers present.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct Pics {
    master: Chip,
    slave: Chip,
}

impl Pics {
    /// Both chips as they stand, for diagnosis.
    pub fn describe(&self) -> String {
        let c = |n: &str, c: &Chip| {
            format!(
                "{n}: irr {:#04x} isr {:#04x} imr {:#04x} lines {:#04x} elcr {:#04x} base {:#x}",
                c.irr, c.isr, c.imr, c.lines, c.elcr, c.vector_base
            )
        };
        format!(
            "8259 {}; {}",
            c("master", &self.master),
            c("slave", &self.slave)
        )
    }
}

impl Default for Pics {
    fn default() -> Self {
        Self::new()
    }
}

impl Pics {
    pub fn new() -> Pics {
        Pics {
            master: Chip::new(0xf8),
            slave: Chip::new(0xde),
        }
    }

    /// Set the level of ISA line `irq` (0 to 15). An edge-triggered line requests an interrupt on a rising edge.
    pub fn set_irq(&mut self, irq: u8, level: bool) {
        if irq < 8 {
            self.master.set_line(irq, level);
        } else {
            self.slave.set_line(irq - 8, level);
        }
        self.cascade();
    }

    /// The slave's output is the master's line 2.
    fn cascade(&mut self) {
        let out = self.slave.pending().is_some();
        self.master.set_line(2, out);
    }

    /// The vector of the interrupt the controllers present to the processor, if any (not yet acknowledged).
    pub fn pending(&self) -> Option<u8> {
        let irq = self.master.pending()?;
        if irq == 2 {
            Some(self.slave.vector_base + self.slave.pending().unwrap_or(7))
        } else {
            Some(self.master.vector_base + irq)
        }
    }

    /// The processor acknowledges the interrupt: its vector (a spurious one, line 7 or 15, if the request went
    /// away).
    pub fn acknowledge(&mut self) -> u8 {
        let Some(irq) = self.master.pending() else {
            return self.master.vector_base + 7;
        };
        self.master.ack(irq);
        let v = if irq == 2 {
            match self.slave.pending() {
                Some(s) => {
                    self.slave.ack(s);
                    self.slave.vector_base + s
                }
                None => self.slave.vector_base + 7,
            }
        } else {
            self.master.vector_base + irq
        };
        self.cascade();
        v
    }

    fn poll_read(&mut self, slave: bool) -> u8 {
        let chip = if slave {
            &mut self.slave
        } else {
            &mut self.master
        };
        chip.poll = false;
        match chip.pending() {
            Some(irq) => {
                chip.ack(irq);
                0x80 | irq
            }
            None => 0,
        }
    }

    pub fn read(&mut self, port: u16) -> u8 {
        match port {
            0x20 | 0xa0 => {
                let slave = port == 0xa0;
                let chip = if slave { &self.slave } else { &self.master };
                if chip.poll {
                    let v = self.poll_read(slave);
                    self.cascade();
                    return v;
                }
                if chip.read_isr { chip.isr } else { chip.irr }
            }
            0x21 => self.master.imr,
            0xa1 => self.slave.imr,
            0x4d0 => self.master.elcr,
            0x4d1 => self.slave.elcr,
            _ => 0xff,
        }
    }

    pub fn write(&mut self, port: u16, v: u8) {
        match port {
            0x20 => self.master.write_command(v),
            0x21 => self.master.write_data(v),
            0xa0 => self.slave.write_command(v),
            0xa1 => self.slave.write_data(v),
            0x4d0 => self.master.elcr = v & self.master.elcr_mask,
            0x4d1 => self.slave.elcr = v & self.slave.elcr_mask,
            _ => {}
        }
        self.cascade();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The initialization a BIOS or an operating system does: vectors 0x20 and 0x28, cascade on line 2.
    fn init() -> Pics {
        let mut p = Pics::new();
        for (port, v) in [
            (0x20, 0x11),
            (0x21, 0x20),
            (0x21, 0x04),
            (0x21, 0x01),
            (0xa0, 0x11),
            (0xa1, 0x28),
            (0xa1, 0x02),
            (0xa1, 0x01),
        ] {
            p.write(port, v);
        }
        p
    }

    #[test]
    fn edge_requests_priorities_and_eoi() {
        let mut p = init();
        p.set_irq(4, true);
        p.set_irq(1, true);
        assert_eq!(p.pending(), Some(0x21));
        assert_eq!(p.acknowledge(), 0x21);
        // line 4 waits while line 1 is in service
        assert_eq!(p.pending(), None);
        p.write(0x20, 0x20);
        assert_eq!(p.acknowledge(), 0x24);
        // an edge is one request: no second one while the line stays high
        p.write(0x20, 0x20);
        assert_eq!(p.pending(), None);
        p.set_irq(4, false);
        p.set_irq(4, true);
        assert_eq!(p.pending(), Some(0x24));
    }

    #[test]
    fn slave_through_the_cascade_and_masks() {
        let mut p = init();
        p.write(0xa1, 0x02);
        p.set_irq(9, true);
        assert_eq!(p.pending(), None, "masked on the slave");
        p.write(0xa1, 0x00);
        assert_eq!(p.pending(), Some(0x29));
        assert_eq!(p.acknowledge(), 0x29);
        p.write(0xa0, 0x20);
        p.write(0x20, 0x20);
        // level-triggered (ELCR): the request stays while the line is high
        p.write(0x4d1, 0x02);
        assert_eq!(p.read(0x4d1), 0x02);
        p.set_irq(9, true);
        assert_eq!(p.acknowledge(), 0x29);
        p.write(0xa0, 0x20);
        p.write(0x20, 0x20);
        assert_eq!(p.pending(), Some(0x29));
        // the request goes away before it is acknowledged: the master's edge is latched, the slave answers with its
        // spurious vector (line 7), as the data sheet says
        p.set_irq(9, false);
        assert_eq!(p.acknowledge(), 0x2f);
        assert_eq!(p.pending(), None);
    }
}
