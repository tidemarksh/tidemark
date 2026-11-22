//! QEMU's standard VGA (PCI 1234:1111, `docs/specs/standard-vga.rst`), as OVMF's `QemuVideoDxe` and Linux's bochs
//! driver use it: the frame buffer behind BAR0, and in BAR2 the EDID blob (0x000), the VGA
//! registers (0x400, ports 0x3c0-0x3df), the bochs display interface (0x500) and QEMU's extended registers (0x600).
//! The bochs interface is also at ports 0x1ce/0x1cf.
//!
//! The frame buffer is ordinary memory of the machine's store: the machine places it at BAR0's address
//! ([`StdVga::take_placement`], `PhysMem::map`), so the guest draws at the speed of RAM. The legacy VGA modes (text,
//! planar, the 0xa0000 window) are not there: they are a BIOS's, and UEFI guests do not use them.

/// The bochs display interface's registers.
const ID: usize = 0;
const XRES: usize = 1;
const YRES: usize = 2;
const BPP: usize = 3;
const ENABLE: usize = 4;
const BANK: usize = 5;
const VIRT_WIDTH: usize = 6;
const VIRT_HEIGHT: usize = 7;
const X_OFFSET: usize = 8;
const Y_OFFSET: usize = 9;
const VIDEO_MEMORY_64K: usize = 10;
const ID5: u16 = 0xb0c5;
const ENABLED: u16 = 0x01;
const GETCAPS: u16 = 0x02;
const MAX_XRES: u16 = 16000;
const MAX_YRES: u16 = 12000;
const MAX_BPP: u16 = 32;
pub const MMIO_SIZE: u64 = 0x1000;

/// What is on the screen: a mode the guest set.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    /// bytes from one line to the next
    pub stride: u32,
    /// where the first pixel is, from the frame buffer's start
    pub offset: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct StdVga {
    #[serde(with = "crate::state::bytes")]
    cfg: [u8; 256],
    vram: u64,
    regs: [u16; 16],
    index: u16,
    #[serde(with = "crate::state::bytes")]
    edid: [u8; 128],
    /// where BAR0 decodes now (none: memory decoding off)
    placed: Option<u64>,
    told: Option<u64>,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

impl StdVga {
    /// Take a saved state (Suspend). The frame buffer is placed again where the guest put it (the machine maps it at
    /// its next look).
    pub fn restore(&mut self, mut saved: StdVga) {
        saved.told = None;
        *self = saved;
    }

    /// A card with `vram` bytes of frame buffer (a power of two), its BARs at `fb` and `mmio` until the guest moves
    /// them, telling the guest (in its EDID) that the screen prefers `width` x `height`.
    pub fn new(vram: u64, fb: u64, mmio: u64, width: u32, height: u32) -> StdVga {
        let mut c = [0u8; 256];
        put16(&mut c, 0x00, 0x1234);
        put16(&mut c, 0x02, 0x1111);
        c[0x08] = 0x02; // revision
        c[0x0a] = 0x00; // VGA-compatible
        c[0x0b] = 0x03; // display
        put32(&mut c, 0x10, fb as u32 | 0x8); // prefetchable 32-bit memory
        put32(&mut c, 0x18, mmio as u32);
        put16(&mut c, 0x2c, 0x1af4);
        put16(&mut c, 0x2e, 0x1100);
        let mut v = StdVga {
            cfg: c,
            vram,
            regs: [0; 16],
            index: 0,
            edid: [0; 128],
            placed: None,
            told: None,
        };
        v.regs[ID] = ID5;
        v.regs[BPP] = 8;
        v.regs[VIDEO_MEMORY_64K] = (vram >> 16) as u16;
        v.set_preferred(width, height);
        v
    }

    pub fn vram(&self) -> u64 {
        self.vram
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
        let r = reg as usize;
        u32::from_le_bytes(self.cfg[r..r + 4].try_into().unwrap())
    }

    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        let bytes = v.to_le_bytes();
        for (k, &b) in bytes.iter().enumerate().take(size as usize) {
            let at = reg as usize + k;
            match at {
                0x04 => self.cfg[at] = b & 0x03, // I/O and memory space
                // BAR0: the frame buffer's size, prefetchable; BAR2: 4 KiB
                0x10..=0x13 => {
                    let mask = !((self.vram - 1) as u32).to_le_bytes()[at - 0x10];
                    self.cfg[at] = if at == 0x10 {
                        (b & mask) | 0x8
                    } else {
                        b & mask
                    };
                }
                0x18 => self.cfg[at] = 0,
                0x19 => self.cfg[at] = b & 0xf0,
                0x1a | 0x1b => self.cfg[at] = b,
                0x3c => self.cfg[at] = b,
                _ => {}
            }
        }
        let bar0 = u32::from_le_bytes(self.cfg[0x10..0x14].try_into().unwrap()) as u64 & !0xf;
        // (a BAR being sized, all ones, is not a place)
        let sizing = bar0 == (!(self.vram - 1) & 0xffff_ffff);
        self.placed = (self.cfg[4] & 2 != 0 && bar0 != 0 && !sizing).then_some(bar0);
    }

    /// Where the frame buffer is to be in the guest's memory now, if that changed since this was last asked: Some(None)
    /// removes it.
    pub fn take_placement(&mut self) -> Option<Option<u64>> {
        (self.placed != self.told).then(|| {
            self.told = self.placed;
            self.placed
        })
    }

    fn mmio_base(&self) -> Option<u64> {
        let b = u32::from_le_bytes(self.cfg[0x18..0x1c].try_into().unwrap()) as u64 & !0xf;
        (self.cfg[4] & 2 != 0 && b != 0).then_some(b)
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let base = self.mmio_base()?;
        if pa < base || pa >= base + MMIO_SIZE {
            return None;
        }
        let off = pa - base;
        let mut v = 0u64;
        for k in 0..size as u64 {
            v |= (self.mmio_byte(off + k) as u64) << (8 * k);
        }
        Some(v)
    }

    fn mmio_byte(&self, off: u64) -> u8 {
        match off {
            0x000..=0x07f => self.edid[off as usize],
            0x500..=0x51f => {
                let r = self.reg_read(((off - 0x500) / 2) as usize);
                r.to_le_bytes()[(off & 1) as usize]
            }
            // QEMU's extended registers: their size, and the frame buffer's byte order (little-endian)
            0x600..=0x603 => 8u32.to_le_bytes()[(off - 0x600) as usize],
            0x604..=0x607 => 0x1e1e_1e1eu32.to_le_bytes()[(off - 0x604) as usize],
            _ => 0,
        }
    }

    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64) -> bool {
        let Some(base) = self.mmio_base() else {
            return false;
        };
        if pa < base || pa >= base + MMIO_SIZE {
            return false;
        }
        let off = pa - base;
        if (0x500..0x520).contains(&off) && off & 1 == 0 && size >= 2 {
            self.reg_write(((off - 0x500) / 2) as usize, v as u16);
        }
        // (the VGA registers, the palette and QEMU's byte order are accepted and not used: the frame buffer is
        // 32 bits a pixel, little-endian)
        true
    }

    /// The bochs interface at its ports: index (0x1ce), data (0x1cf, 0x1d0). True if the port was the card's.
    pub fn io_out(&mut self, port: u16, v: u32) -> bool {
        match port {
            0x1ce => self.index = v as u16,
            0x1cf | 0x1d0 => self.reg_write(self.index as usize, v as u16),
            0x3c0..=0x3df => {}
            _ => return false,
        }
        true
    }

    pub fn io_in(&mut self, port: u16) -> Option<u32> {
        match port {
            0x1ce => Some(self.index as u32),
            0x1cf | 0x1d0 => Some(self.reg_read(self.index as usize) as u32),
            0x3c0..=0x3df => Some(0),
            _ => None,
        }
    }

    fn reg_read(&self, r: usize) -> u16 {
        let caps = self.regs[ENABLE] & GETCAPS != 0;
        match r {
            XRES if caps => MAX_XRES,
            YRES if caps => MAX_YRES,
            BPP if caps => MAX_BPP,
            0..=10 => self.regs[r],
            _ => 0,
        }
    }

    fn reg_write(&mut self, r: usize, v: u16) {
        match r {
            // (the ID is written by a driver to say which interface it speaks: it reads back the newest)
            ID | VIDEO_MEMORY_64K => {}
            XRES | YRES => self.regs[r] = v.min(if r == XRES { MAX_XRES } else { MAX_YRES }),
            BPP => {
                self.regs[r] = if matches!(v, 8 | 15 | 16 | 24 | 32) {
                    v
                } else {
                    32
                }
            }
            ENABLE => {
                // turning a mode on makes the virtual screen the mode's size, at offset 0, as QEMU's card does
                // (`hw/display/vga.c`, `vbe_ioport_write_data`)
                if v & ENABLED != 0 && self.regs[ENABLE] & ENABLED == 0 {
                    self.regs[VIRT_WIDTH] = self.regs[XRES];
                    self.regs[VIRT_HEIGHT] = self.regs[YRES];
                    self.regs[X_OFFSET] = 0;
                    self.regs[Y_OFFSET] = 0;
                }
                self.regs[r] = v;
            }
            BANK | VIRT_WIDTH | VIRT_HEIGHT | X_OFFSET | Y_OFFSET => self.regs[r] = v,
            _ => {}
        }
    }

    /// The mode on the screen, if the guest enabled one that fits the frame buffer: 15, 16, 24 or 32 bits a pixel
    /// (8, with a palette, is not shown).
    pub fn mode(&self) -> Option<Mode> {
        let r = &self.regs;
        let bpp = r[BPP] as u32;
        if r[ENABLE] & ENABLED == 0 || !matches!(bpp, 15 | 16 | 24 | 32) {
            return None;
        }
        let bytes = bpp.div_ceil(8);
        let (w, h) = (r[XRES] as u32, r[YRES] as u32);
        let stride = r[VIRT_WIDTH].max(r[XRES]) as u32 * bytes;
        let offset = r[Y_OFFSET] as u32 * stride + r[X_OFFSET] as u32 * bytes;
        let end = offset as u64 + stride as u64 * h.saturating_sub(1) as u64 + (w * bytes) as u64;
        (w > 0 && h > 0 && end <= self.vram).then_some(Mode {
            width: w,
            height: h,
            bpp,
            stride,
            offset,
        })
    }

    /// The screen size the guest is told the screen prefers (its EDID): what it sets when it next chooses a mode.
    pub fn set_preferred(&mut self, width: u32, height: u32) {
        self.edid = edid(width.clamp(640, 4096), height.clamp(480, 4096));
    }
}

/// An EDID 1.4 for a digital display whose preferred mode is `w` x `h` at 60 Hz (a detailed timing with CVT reduced
/// blanking), named "TIDEMARK".
pub(crate) fn edid(w: u32, h: u32) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    // manufacturer "TDM" (5 bits a letter), product 1, serial 0, week 1 of 2026
    let m = (((b'T' - b'@') as u16) << 10) | (((b'D' - b'@') as u16) << 5) | (b'M' - b'@') as u16;
    e[8..10].copy_from_slice(&m.to_be_bytes());
    e[10] = 1;
    e[16] = 1;
    e[17] = (2026 - 1990) as u8;
    e[18] = 1;
    e[19] = 4;
    e[20] = 0xa5; // digital, 8 bits a colour, DisplayPort
    e[21] = (w / 40) as u8; // size in cm (about 100 dpi)
    e[22] = (h / 40) as u8;
    e[23] = 120; // gamma 2.2
    e[24] = 0x06; // sRGB, the preferred mode is the first timing
    // chromaticity of sRGB
    e[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    e[35] = 0x21; // 640x480 and 800x600 at 60 Hz
    e[36] = 0x08; // 1024x768 at 60 Hz
    for k in 0..8 {
        e[38 + 2 * k] = 1;
        e[39 + 2 * k] = 1;
    }
    // the preferred mode: CVT reduced blanking (160 pixels of horizontal blanking, 460 us of vertical)
    let (hb, hfp, hsw) = (160u32, 48u32, 32u32);
    let line_hz = 60.0 * (h as f64) / (1.0 - 60.0 * 460e-6);
    let vb = ((line_hz * 460e-6).ceil() as u32).max(8);
    let (vfp, vsw) = (3u32, 6u32);
    let clock_10khz = ((w + hb) as f64 * (h + vb) as f64 * 60.0 / 10_000.0).round() as u32;
    let d = &mut e[54..72];
    d[0..2].copy_from_slice(&(clock_10khz as u16).to_le_bytes());
    d[2] = w as u8;
    d[3] = hb as u8;
    d[4] = (((w >> 8) & 0xf) << 4 | ((hb >> 8) & 0xf)) as u8;
    d[5] = h as u8;
    d[6] = vb as u8;
    d[7] = (((h >> 8) & 0xf) << 4 | ((vb >> 8) & 0xf)) as u8;
    d[8] = hfp as u8;
    d[9] = hsw as u8;
    d[10] = ((vfp & 0xf) << 4 | (vsw & 0xf)) as u8;
    d[11] = (((hfp >> 8) & 3) << 6 | ((hsw >> 8) & 3) << 4) as u8;
    d[12] = (w / 4) as u8; // image size in mm
    d[13] = (h / 4) as u8;
    d[14] = ((((w / 4) >> 8) & 0xf) << 4 | (((h / 4) >> 8) & 0xf)) as u8;
    d[17] = 0x1a; // digital separate sync, +h -v
    // the display's name
    e[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
    let mut name = *b"TIDEMARK\n    ";
    name[9..].fill(b' ');
    e[77..90].copy_from_slice(&name);
    // the range of rates: 50-75 Hz vertical, 30-160 kHz horizontal, 600 MHz
    e[90..108].copy_from_slice(&[
        0, 0, 0, 0xfd, 0, 50, 75, 30, 160, 60, 0x01, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
    ]);
    // (an unused descriptor)
    e[108..113].copy_from_slice(&[0, 0, 0, 0x10, 0]);
    let sum = e[..127].iter().fold(0u8, |s, &b| s.wrapping_add(b));
    e[127] = 0u8.wrapping_sub(sum);
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driver_sets_a_mode_and_places_the_frame_buffer() {
        let mut v = StdVga::new(16 << 20, 0xc100_0000, 0xc0f0_1000, 1600, 900);
        // sizing BAR0 says 16 MiB, prefetchable
        v.cfg_write(0x10, 4, 0xffff_ffff);
        assert_eq!(v.cfg_read(0x10), 0xff00_0008);
        v.cfg_write(0x10, 4, 0x8000_0000);
        v.cfg_write(0x18, 4, 0x8100_0000);
        assert_eq!(v.take_placement(), None, "not decoding yet");
        v.cfg_write(0x04, 2, 0x03);
        assert_eq!(v.take_placement(), Some(Some(0x8000_0000)));
        assert_eq!(v.take_placement(), None);
        // the EDID OVMF reads: magic, and the preferred mode in the first descriptor
        let e: Vec<u8> = (0..128)
            .map(|k| v.mmio_read(0x8100_0000 + k, 1).unwrap() as u8)
            .collect();
        assert_eq!(&e[0..2], &[0x00, 0xff]);
        assert_eq!(e[56] as u32 | ((e[58] as u32 & 0xf0) << 4), 1600);
        assert_eq!(e[59] as u32 | ((e[61] as u32 & 0xf0) << 4), 900);
        assert_eq!(e.iter().fold(0u8, |s, &b| s.wrapping_add(b)), 0);
        // OVMF's mode set, through the registers in BAR2
        let reg = |v: &mut StdVga, r: u64, x: u16| {
            assert!(v.mmio_write(0x8100_0500 + 2 * r, 2, x as u64))
        };
        assert_eq!(v.mmio_read(0x8100_0500, 2), Some(0xb0c5));
        reg(&mut v, 4, 0);
        reg(&mut v, 3, 32);
        reg(&mut v, 1, 1600);
        reg(&mut v, 6, 1600);
        reg(&mut v, 2, 900);
        reg(&mut v, 7, 900);
        reg(&mut v, 4, 0x41);
        assert_eq!(
            v.mode(),
            Some(Mode {
                width: 1600,
                height: 900,
                bpp: 32,
                stride: 6400,
                offset: 0
            })
        );
        // a page flip (Linux's bochs driver): the second buffer below the first
        reg(&mut v, 9, 900);
        assert_eq!(v.mode().unwrap().offset, 900 * 6400);
        // 24 bits a pixel (GRUB's bochs driver); enabling resets the virtual screen to the mode
        reg(&mut v, 4, 0);
        reg(&mut v, 3, 24);
        reg(&mut v, 1, 800);
        reg(&mut v, 2, 600);
        reg(&mut v, 4, 0x01);
        assert_eq!(
            v.mode(),
            Some(Mode {
                width: 800,
                height: 600,
                bpp: 24,
                stride: 2400,
                offset: 0
            })
        );
        reg(&mut v, 4, 0);
        reg(&mut v, 3, 32);
        reg(&mut v, 1, 1600);
        reg(&mut v, 2, 900);
        reg(&mut v, 4, 0x41);
        // memory decoding off: the frame buffer is removed
        v.cfg_write(0x04, 2, 0x01);
        assert_eq!(v.take_placement(), Some(None));
    }
}
