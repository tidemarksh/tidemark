//! The chipset of the q35 machine: the memory controller hub (MCH, Intel 82Q35, 00:00.0), the LPC bridge of the I/O
//! controller hub (ICH9, 00:1f.0) and the ICH9's power management registers. Written from Intel's Q35 and ICH9 data
//! sheets and from what EDK2's OVMF (BSD) expects of them (`OvmfPkg/Include/IndustryStandard/Q35MchIch9.h`).
//!
//! What is kept: the registers the firmware and the operating system program (the PCI Express configuration window
//! PCIEXBAR, PAM, the power management base PMBASE and ACPI_EN, RCBA, the PCI interrupt routing), and the power
//! management block (PM1 status, enable and control, the ACPI timer, GPE0). SMM is not modelled: its registers keep
//! what is written and change nothing.

use crate::pit::PIT_HZ;

pub const MCH_DEVICE_ID: u16 = 0x29c0;
pub const LPC_DEVICE_ID: u16 = 0x2918;
/// LPC registers
const PMBASE: usize = 0x40;
const ACPI_CNTL: usize = 0x44;
const ACPI_EN: u8 = 0x80;
const RCBA: usize = 0xf0;
/// MCH registers
const PCIEXBAR: usize = 0x60;

/// The ACPI timer's clock (Hz): 3.579545 MHz, three times the 8254's.
pub const PM_TIMER_HZ: u64 = PIT_HZ * 3;
/// The power management block's size in I/O ports.
pub const PM_SIZE: u16 = 0x80;
/// SLP_TYP of the soft-off state (S5) on the ICH9, as the DSDT gives it (`\_S5`).
pub const SLP_TYP_S5: u32 = 7;

/// A 256-byte PCI configuration space whose writable bits are given by a mask.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ConfigSpace {
    #[serde(with = "tm_devices::state::bytes")]
    bytes: [u8; 256],
    #[serde(with = "tm_devices::state::bytes")]
    writable: [u8; 256],
}

impl ConfigSpace {
    fn new() -> ConfigSpace {
        ConfigSpace {
            bytes: [0; 256],
            writable: [0; 256],
        }
    }
    fn set16(&mut self, at: usize, v: u16) {
        self.bytes[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn set32(&mut self, at: usize, v: u32) {
        self.bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn get32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }
    fn writable(&mut self, at: usize, mask: &[u8]) {
        self.writable[at..at + mask.len()].copy_from_slice(mask);
    }
    /// The dword at `reg` (aligned).
    pub fn read(&self, reg: u32) -> u32 {
        let r = (reg & 0xfc) as usize;
        if reg >= 0x100 {
            return 0;
        }
        self.get32(r)
    }
    /// Write `size` bytes of `v` at `reg`.
    pub fn write(&mut self, reg: u32, size: u32, v: u32) {
        for k in 0..size as usize {
            let at = reg as usize + k;
            if at >= 256 {
                break;
            }
            let b = (v >> (8 * k)) as u8;
            let m = self.writable[at];
            self.bytes[at] = (self.bytes[at] & !m) | (b & m);
        }
    }
}

fn header(device: u16, class: u32, header_type: u8) -> ConfigSpace {
    let mut c = ConfigSpace::new();
    c.set16(0x00, 0x8086);
    c.set16(0x02, device);
    c.set32(0x08, class << 8 | 0x02);
    c.bytes[0x0e] = header_type;
    c.set16(0x2c, 0x1af4);
    c.set16(0x2e, 0x1100);
    // command: memory and I/O decoding, bus master
    c.writable(0x04, &[0x07, 0x00]);
    c
}

/// The memory controller hub, 00:00.0.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Mch {
    pub cfg: ConfigSpace,
}

impl Default for Mch {
    fn default() -> Self {
        Self::new()
    }
}

impl Mch {
    pub fn new() -> Mch {
        let mut c = header(MCH_DEVICE_ID, 0x06_00_00, 0);
        c.set16(0x04, 0x0006);
        // PCIEXBAR: base (bits 35..28 for a 256-bus window), length, enable
        c.writable(PCIEXBAR, &[0x07, 0x00, 0x00, 0xf0]);
        c.writable(PCIEXBAR + 4, &[0x0f, 0x00, 0x00, 0x00]);
        // GGC, PAM0..6, SMRAM, ESMRAMC (kept, no effect)
        c.writable(0x52, &[0xff, 0xff]);
        c.writable(0x90, &[0x30, 0x33, 0x33, 0x33, 0x33, 0x33, 0x33]);
        c.bytes[0x9d] = 0x02;
        c.bytes[0x9e] = 0x38;
        c.writable(0x9d, &[0x78, 0x87]);
        Mch { cfg: c }
    }

    /// The PCI Express configuration window: (base, bytes) when enabled.
    pub fn pciexbar(&self) -> Option<(u64, u64)> {
        let lo = self.cfg.get32(PCIEXBAR);
        let hi = self.cfg.get32(PCIEXBAR + 4);
        if lo & 1 == 0 {
            return None;
        }
        // length: 0 = 256 buses (256 MiB), 1 = 128, 2 = 64
        let buses = match (lo >> 1) & 3 {
            1 => 128,
            2 => 64,
            _ => 256,
        };
        let base = ((hi as u64) << 32) | (lo & 0xf000_0000) as u64;
        Some((base, buses << 20))
    }

    /// As the firmware leaves it: the window at `base`, 256 buses (for a machine started without firmware).
    pub fn set_pciexbar(&mut self, base: u64) {
        self.cfg.set32(PCIEXBAR, (base as u32 & 0xf000_0000) | 1);
        self.cfg.set32(PCIEXBAR + 4, (base >> 32) as u32);
    }
}

/// The LPC bridge, 00:1f.0.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Lpc {
    pub cfg: ConfigSpace,
}

impl Default for Lpc {
    fn default() -> Self {
        Self::new()
    }
}

impl Lpc {
    pub fn new() -> Lpc {
        // (multi-function, as on the ICH9: the other functions are absent here)
        let mut c = header(LPC_DEVICE_ID, 0x06_01_00, 0x80);
        c.set16(0x04, 0x0007);
        // PMBASE: I/O space indicator, bits 15..7 writable
        c.set32(PMBASE, 1);
        c.writable(PMBASE, &[0x80, 0xff, 0x00, 0x00]);
        // ACPI_CNTL: ACPI_EN, SCI_IRQ_SEL (0: IRQ 9)
        c.writable(ACPI_CNTL, &[0x87]);
        // PIRQA..D, PIRQE..H routing: disabled (bit 7) at reset
        for at in [0x60, 0x61, 0x62, 0x63, 0x68, 0x69, 0x6a, 0x6b] {
            c.bytes[at] = 0x80;
            c.writable(at, &[0x8f]);
        }
        c.writable(RCBA, &[0x01, 0xc0, 0xff, 0xff]);
        Lpc { cfg: c }
    }

    /// The power management block's base port, when ACPI is enabled.
    pub fn pm_base(&self) -> Option<u16> {
        (self.cfg.bytes[ACPI_CNTL] & ACPI_EN != 0).then(|| (self.cfg.get32(PMBASE) & 0xff80) as u16)
    }

    /// As the firmware leaves it: the power management block at `base`, ACPI enabled.
    pub fn set_pm_base(&mut self, base: u16) {
        self.cfg.set32(PMBASE, (base as u32 & 0xff80) | 1);
        self.cfg.bytes[ACPI_CNTL] |= ACPI_EN;
    }
}

/// PM1 status and enable bits.
pub mod pm1 {
    pub const TMR: u16 = 1 << 0;
    pub const GBL: u16 = 1 << 5;
    pub const PWRBTN: u16 = 1 << 8;
    pub const RTC: u16 = 1 << 10;
    pub const WAK: u16 = 1 << 15;
}
const SCI_EN: u32 = 1 << 0;
const SLP_EN: u32 = 1 << 13;

/// What a write to the power management block asks of the machine.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PmRequest {
    PowerOff,
}

/// The ICH9 power management block (at PMBASE).
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Pm {
    pub sts: u16,
    pub en: u16,
    pub cnt: u32,
    pub gpe_sts: u64,
    pub gpe_en: u64,
    smi_en: u32,
    smi_sts: u32,
}

impl Default for Pm {
    fn default() -> Self {
        Self::new()
    }
}

impl Pm {
    pub fn new() -> Pm {
        // (no SMI handler: the block is in ACPI mode from the start, SCI_EN set; the FADT has no SMI command port)
        Pm {
            sts: 0,
            en: 0,
            cnt: SCI_EN,
            gpe_sts: 0,
            gpe_en: 0,
            smi_en: 0,
            smi_sts: 0,
        }
    }

    /// The ACPI timer: 24 bits at 3.579545 MHz.
    fn timer(now_ns: u64) -> u32 {
        ((now_ns as u128 * PM_TIMER_HZ as u128 / 1_000_000_000) as u32) & 0x00ff_ffff
    }

    /// The SCI line (ISA line 9, level-triggered).
    pub fn sci(&self) -> bool {
        self.cnt & SCI_EN != 0 && (self.sts & self.en != 0 || self.gpe_sts & self.gpe_en != 0)
    }

    /// The power button was pressed.
    pub fn power_button(&mut self) {
        self.sts |= pm1::PWRBTN;
    }

    pub fn read(&mut self, off: u16, size: u32, now_ns: u64) -> u32 {
        let reg = |v: u64, at: u16| (v >> (8 * (off - at))) as u32;
        let v = match off {
            0x00..=0x01 => reg(self.sts as u64 | (self.en as u64) << 16, 0),
            0x02..=0x03 => reg(self.en as u64, 2),
            0x04..=0x07 => reg(self.cnt as u64 & !(SLP_EN as u64), 4),
            0x08..=0x0b => reg(Self::timer(now_ns) as u64, 8),
            0x20..=0x27 => reg(self.gpe_sts, 0x20),
            0x28..=0x2f => reg(self.gpe_en, 0x28),
            0x30..=0x33 => reg(self.smi_en as u64, 0x30),
            0x34..=0x37 => reg(self.smi_sts as u64, 0x34),
            _ => 0,
        };
        if size >= 4 {
            v
        } else {
            v & ((1 << (8 * size)) - 1)
        }
    }

    pub fn write(&mut self, off: u16, size: u32, v: u32) -> Option<PmRequest> {
        // (writes are taken byte by byte: a 16-bit write to PM1_STS clears with both bytes)
        let mut request = None;
        for k in 0..size as u16 {
            let b = (v >> (8 * k)) as u8;
            let at = off + k;
            match at {
                0x00..=0x01 => self.sts &= !((b as u16) << (8 * at)),
                0x02..=0x03 => {
                    let sh = 8 * (at - 0x02);
                    self.en = (self.en & !(0xff << sh)) | ((b as u16) << sh);
                }
                0x04..=0x07 => {
                    let sh = 8 * (at - 0x04) as u32;
                    let new = (self.cnt & !(0xff << sh)) | ((b as u32) << sh);
                    if new & SLP_EN != 0 && (new >> 10) & 7 == SLP_TYP_S5 {
                        request = Some(PmRequest::PowerOff);
                    }
                    self.cnt = new & !SLP_EN;
                }
                0x20..=0x27 => self.gpe_sts &= !((b as u64) << (8 * (at - 0x20))),
                0x28..=0x2f => {
                    let sh = 8 * (at - 0x28) as u64;
                    self.gpe_en = (self.gpe_en & !(0xff << sh)) | ((b as u64) << sh);
                }
                0x30..=0x33 => {
                    let sh = 8 * (at - 0x30) as u32;
                    self.smi_en = (self.smi_en & !(0xff << sh)) | ((b as u32) << sh);
                }
                0x34..=0x37 => self.smi_sts &= !((b as u32) << (8 * (at - 0x34))),
                _ => {}
            }
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_programs_pmbase_and_pciexbar() {
        let mut lpc = Lpc::new();
        assert_eq!(lpc.pm_base(), None);
        lpc.cfg.write(0x40, 4, 0x0600);
        lpc.cfg.write(0x44, 1, 0x80);
        assert_eq!(lpc.pm_base(), Some(0x600));
        assert_eq!(lpc.cfg.read(0x40), 0x601);
        let mut mch = Mch::new();
        assert_eq!(mch.cfg.read(0) & 0xffff_0000, 0x29c0_0000);
        mch.cfg.write(0x60, 4, 0);
        mch.cfg.write(0x64, 4, 0);
        mch.cfg.write(0x60, 4, 0xe000_0001);
        assert_eq!(mch.pciexbar(), Some((0xe000_0000, 256 << 20)));
    }

    #[test]
    fn power_button_sci_and_soft_off() {
        let mut pm = Pm::new();
        pm.power_button();
        assert!(!pm.sci(), "not enabled");
        pm.write(0x02, 2, pm1::PWRBTN as u32);
        assert!(pm.sci());
        pm.write(0x00, 2, pm1::PWRBTN as u32);
        assert!(!pm.sci(), "cleared by writing 1");
        assert_eq!(
            pm.write(0x04, 2, (SLP_TYP_S5 << 10) | SLP_EN | 1),
            Some(PmRequest::PowerOff)
        );
        // the timer counts at 3.58 MHz
        let t = pm.read(0x08, 4, 1_000_000_000);
        assert_eq!(t, 3_579_546 & 0xff_ffff);
    }
}
