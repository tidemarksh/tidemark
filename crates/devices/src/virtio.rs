//! virtio 1.x block device on PCI (modern interface), one split virtqueue, MSI-X.
//!
//! Register writes only record what to do; requests run in `process`, called by the machine after the instruction that
//! notified the queue (the device then has the guest RAM to itself).

use crate::{Disk, Msi};
use tm_memory::PhysMem;

/// where the BAR is placed (inside the PCI window of the DSDT host bridge)
pub const BAR0_DEFAULT: u64 = 0xc000_0000;
const BAR_SIZE: u64 = 0x8000;
const COMMON: u64 = 0x0000;
const ISR: u64 = 0x1000;
const DEVCFG: u64 = 0x2000;
const NOTIFY: u64 = 0x3000;
const MSIX_TABLE: u64 = 0x4000;
const MSIX_PBA: u64 = 0x5000;
const NOTIFY_MULT: u32 = 4;
const QSIZE_MAX: u16 = 256;
const NVEC: usize = 2;

const F_SEG_MAX: u64 = 1 << 2;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;
const F_INDIRECT: u64 = 1 << 28;
const F_VERSION_1: u64 = 1 << 32;
const FEATURES: u64 = F_SEG_MAX | F_BLK_SIZE | F_FLUSH | F_INDIRECT | F_VERSION_1;

const SEG_MAX: u32 = 126;

#[derive(Clone, Copy, Default)]
struct Queue {
    size: u16,
    msix: u16,
    enable: u16,
    desc: u64,
    driver: u64,
    device: u64,
    last_avail: u16,
    used_idx: u16,
}

pub struct VirtioBlk {
    cfg: [u8; 256],
    bar: u64,
    sectors: u64,
    dev_feat_sel: u32,
    drv_feat_sel: u32,
    drv_features: u64,
    status: u8,
    config_msix: u16,
    qsel: u16,
    q: Queue,
    isr: u8,
    msix: [[u32; 4]; NVEC],
    pub notify_pending: bool,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

impl VirtioBlk {
    pub fn new(disk_bytes: u64) -> VirtioBlk {
        let mut c = [0u8; 256];
        put16(&mut c, 0x00, 0x1af4);
        put16(&mut c, 0x02, 0x1042);
        put16(&mut c, 0x06, 0x0010); // capability list
        c[0x08] = 1; // revision
        c[0x0a] = 0x80; // subclass: other mass storage
        c[0x0b] = 0x01; // class: mass storage
        put32(&mut c, 0x10, BAR0_DEFAULT as u32 | 0x4); // 64-bit memory BAR
        put32(&mut c, 0x14, (BAR0_DEFAULT >> 32) as u32);
        put16(&mut c, 0x2c, 0x1af4);
        put16(&mut c, 0x2e, 0x1100);
        c[0x34] = 0x40;
        c[0x3d] = 1; // INTA (not used: MSI-X)
        let vcap =
            |c: &mut [u8; 256], at: usize, next: u8, len: u8, ty: u8, off: u32, size: u32| {
                c[at] = 0x09;
                c[at + 1] = next;
                c[at + 2] = len;
                c[at + 3] = ty;
                c[at + 4] = 0; // BAR 0
                put32(c, at + 8, off);
                put32(c, at + 12, size);
            };
        vcap(&mut c, 0x40, 0x50, 16, 1, COMMON as u32, 0x1000);
        vcap(&mut c, 0x50, 0x64, 20, 2, NOTIFY as u32, 0x1000);
        put32(&mut c, 0x60, NOTIFY_MULT);
        vcap(&mut c, 0x64, 0x74, 16, 3, ISR as u32, 0x1000);
        vcap(&mut c, 0x74, 0x84, 16, 4, DEVCFG as u32, 0x1000);
        // MSI-X: table size NVEC, table and PBA in BAR 0
        c[0x84] = 0x11;
        c[0x85] = 0;
        put16(&mut c, 0x86, (NVEC - 1) as u16);
        put32(&mut c, 0x88, MSIX_TABLE as u32);
        put32(&mut c, 0x8c, MSIX_PBA as u32);
        VirtioBlk {
            cfg: c,
            bar: BAR0_DEFAULT,
            sectors: disk_bytes / 512,
            dev_feat_sel: 0,
            drv_feat_sel: 0,
            drv_features: 0,
            status: 0,
            config_msix: 0xffff,
            qsel: 0,
            q: Queue {
                msix: 0xffff,
                ..Default::default()
            },
            isr: 0,
            msix: [[0, 0, 0, 1]; NVEC],
            notify_pending: false,
        }
    }

    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        let r = reg as usize;
        let v = u32::from_le_bytes(self.cfg[r..r + 4].try_into().unwrap());
        v
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        let r = reg as usize;
        let aligned = reg & !3;
        match aligned {
            0x04 => {
                // command (memory, bus master, INTx disable)
                if r == 4 {
                    let c = (v as u16) & 0x0406;
                    put16(&mut self.cfg, 4, c);
                }
            }
            0x10 | 0x14 => {
                // BAR sizing: the low bits of the size are hard-wired to zero
                let mut cur = u32::from_le_bytes(
                    self.cfg[aligned as usize..aligned as usize + 4]
                        .try_into()
                        .unwrap(),
                );
                let nv = if size == 4 {
                    v
                } else {
                    let sh = (reg & 3) * 8;
                    let m = ((1u64 << (size * 8)) - 1) as u32;
                    (cur & !(m << sh)) | ((v & m) << sh)
                };
                if aligned == 0x10 {
                    cur = (nv & !(BAR_SIZE as u32 - 1)) | 0x4;
                } else {
                    cur = nv;
                }
                put32(&mut self.cfg, aligned as usize, cur);
                let lo = u32::from_le_bytes(self.cfg[0x10..0x14].try_into().unwrap()) as u64 & !0xf;
                let hi = u32::from_le_bytes(self.cfg[0x14..0x18].try_into().unwrap()) as u64;
                self.bar = (hi << 32) | lo;
            }
            0x3c => {
                if r == 0x3c {
                    self.cfg[0x3c] = v as u8;
                }
            }
            0x84 => {
                // MSI-X message control: enable (15) and function mask (14)
                if r <= 0x86 && r + size as usize > 0x86 {
                    let off = 0x86 - r;
                    let mc = (v >> (off * 8)) as u16 & 0xc000;
                    let cur = u16::from_le_bytes([self.cfg[0x86], self.cfg[0x87]]) & 0x07ff;
                    put16(&mut self.cfg, 0x86, cur | mc);
                }
            }
            _ => {}
        }
    }
    fn mem_enabled(&self) -> bool {
        self.cfg[4] & 2 != 0
    }
    fn msix_enabled(&self) -> bool {
        self.cfg[0x87] & 0x80 != 0
    }

    fn devcfg(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..8].copy_from_slice(&self.sectors.to_le_bytes());
        put32(&mut b, 0x0c, SEG_MAX);
        put32(&mut b, 0x14, 512);
        put16(&mut b, 0x22, 1);
        b
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        if !self.mem_enabled() || pa < self.bar || pa >= self.bar + BAR_SIZE {
            return None;
        }
        let off = pa - self.bar;
        let n = size as usize;
        let v = match off {
            COMMON..=0x3f => {
                let mut b = [0u8; 0x40];
                let q = self.q;
                let f = FEATURES;
                put32(&mut b, 0x00, self.dev_feat_sel);
                put32(
                    &mut b,
                    0x04,
                    match self.dev_feat_sel {
                        0 => f as u32,
                        1 => (f >> 32) as u32,
                        _ => 0,
                    },
                );
                put32(&mut b, 0x08, self.drv_feat_sel);
                put32(
                    &mut b,
                    0x0c,
                    match self.drv_feat_sel {
                        0 => self.drv_features as u32,
                        1 => (self.drv_features >> 32) as u32,
                        _ => 0,
                    },
                );
                put16(&mut b, 0x10, self.config_msix);
                put16(&mut b, 0x12, 1);
                b[0x14] = self.status;
                b[0x15] = 0;
                put16(&mut b, 0x16, self.qsel);
                if self.qsel == 0 {
                    put16(&mut b, 0x18, if q.size == 0 { QSIZE_MAX } else { q.size });
                    put16(&mut b, 0x1a, q.msix);
                    put16(&mut b, 0x1c, q.enable);
                    put16(&mut b, 0x1e, 0);
                    b[0x20..0x28].copy_from_slice(&q.desc.to_le_bytes());
                    b[0x28..0x30].copy_from_slice(&q.driver.to_le_bytes());
                    b[0x30..0x38].copy_from_slice(&q.device.to_le_bytes());
                }
                let o = off as usize;
                let mut x = [0u8; 8];
                x[..n].copy_from_slice(&b[o..o + n]);
                u64::from_le_bytes(x)
            }
            ISR..=0x1fff => {
                let v = self.isr as u64;
                self.isr = 0;
                v
            }
            DEVCFG..=0x2fff => {
                let o = (off - DEVCFG) as usize;
                let c = self.devcfg();
                let mut x = [0u8; 8];
                if o + n <= 64 {
                    x[..n].copy_from_slice(&c[o..o + n]);
                }
                u64::from_le_bytes(x)
            }
            MSIX_TABLE..=0x4fff => {
                let o = (off - MSIX_TABLE) as usize;
                let (e, w) = (o / 16, (o % 16) / 4);
                if e < NVEC { self.msix[e][w] as u64 } else { 0 }
            }
            MSIX_PBA..=0x5fff => 0,
            _ => 0,
        };
        Some(v)
    }

    /// returns true if the access belonged to the device
    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64, lapic: &mut dyn Msi) -> bool {
        if !self.mem_enabled() || pa < self.bar || pa >= self.bar + BAR_SIZE {
            return false;
        }
        let off = pa - self.bar;
        let _ = lapic;
        match off {
            0x00 => self.dev_feat_sel = v as u32,
            0x08 => self.drv_feat_sel = v as u32,
            0x0c => match self.drv_feat_sel {
                0 => self.drv_features = (self.drv_features & !0xffff_ffff) | (v & 0xffff_ffff),
                1 => {
                    self.drv_features =
                        (self.drv_features & 0xffff_ffff) | ((v & 0xffff_ffff) << 32)
                }
                _ => {}
            },
            0x10 => self.config_msix = v as u16,
            0x14 => {
                let s = v as u8;
                if s == 0 {
                    self.reset();
                } else {
                    let mut s = s;
                    // features must be a subset of what is offered and include VERSION_1
                    if s & 8 != 0
                        && (self.drv_features & !FEATURES != 0
                            || self.drv_features & F_VERSION_1 == 0)
                    {
                        s &= !8;
                    }
                    self.status = s;
                }
            }
            0x16 => self.qsel = v as u16,
            0x18 if self.qsel == 0 => {
                let n = v as u16;
                self.q.size = if n.is_power_of_two() && n <= QSIZE_MAX {
                    n
                } else {
                    QSIZE_MAX
                };
            }
            0x1a if self.qsel == 0 => self.q.msix = v as u16,
            0x1c if self.qsel == 0 => self.q.enable = v as u16,
            0x20 if self.qsel == 0 => {
                if size == 8 {
                    self.q.desc = v;
                } else {
                    self.q.desc = (self.q.desc & !0xffff_ffff) | (v & 0xffff_ffff);
                }
            }
            0x24 if self.qsel == 0 => {
                self.q.desc = (self.q.desc & 0xffff_ffff) | ((v & 0xffff_ffff) << 32)
            }
            0x28 if self.qsel == 0 => {
                if size == 8 {
                    self.q.driver = v;
                } else {
                    self.q.driver = (self.q.driver & !0xffff_ffff) | (v & 0xffff_ffff);
                }
            }
            0x2c if self.qsel == 0 => {
                self.q.driver = (self.q.driver & 0xffff_ffff) | ((v & 0xffff_ffff) << 32)
            }
            0x30 if self.qsel == 0 => {
                if size == 8 {
                    self.q.device = v;
                } else {
                    self.q.device = (self.q.device & !0xffff_ffff) | (v & 0xffff_ffff);
                }
            }
            0x34 if self.qsel == 0 => {
                self.q.device = (self.q.device & 0xffff_ffff) | ((v & 0xffff_ffff) << 32)
            }
            NOTIFY..=0x3fff => {
                if (off - NOTIFY) / NOTIFY_MULT as u64 == 0 {
                    self.notify_pending = true;
                }
            }
            MSIX_TABLE..=0x4fff => {
                let o = (off - MSIX_TABLE) as usize;
                let (e, w) = (o / 16, (o % 16) / 4);
                if e < NVEC {
                    if size == 8 {
                        self.msix[e][w] = v as u32;
                        if w + 1 < 4 {
                            self.msix[e][w + 1] = (v >> 32) as u32;
                        }
                    } else {
                        self.msix[e][w] = v as u32;
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn reset(&mut self) {
        self.status = 0;
        self.drv_features = 0;
        self.dev_feat_sel = 0;
        self.drv_feat_sel = 0;
        self.config_msix = 0xffff;
        self.q = Queue {
            msix: 0xffff,
            ..Default::default()
        };
        self.isr = 0;
        self.notify_pending = false;
    }

    fn interrupt(&mut self, lapic: &mut dyn Msi) {
        self.isr |= 1;
        if !self.msix_enabled() {
            return;
        }
        let v = self.q.msix as usize;
        if v >= NVEC || self.cfg[0x87] & 0x40 != 0 {
            return;
        }
        let e = self.msix[v];
        if e[3] & 1 != 0 {
            return;
        }
        // MSI: address 0xFEExxxxx, data = vector (fixed delivery)
        lapic.msi(e[0], e[2]);
    }

    /// Run the requests the driver made available.
    pub fn process(&mut self, mmu: &PhysMem, host: &mut dyn Disk, lapic: &mut dyn Msi) {
        self.notify_pending = false;
        if self.status & 4 == 0 || self.q.enable == 0 || self.q.size == 0 {
            return;
        }
        let q = self.q;
        let rd16 = |m: &PhysMem, a: u64| {
            let mut b = [0u8; 2];
            let _ = m.read(a, &mut b);
            u16::from_le_bytes(b)
        };
        let mut done = 0;
        loop {
            let avail = rd16(mmu, q.driver + 2);
            if self.q.last_avail == avail {
                break;
            }
            let head = rd16(mmu, q.driver + 4 + 2 * (self.q.last_avail % q.size) as u64);
            self.q.last_avail = self.q.last_avail.wrapping_add(1);
            let written = self.request(mmu, host, head);
            // used ring entry, then the index
            let ue = q.device + 4 + 8 * (self.q.used_idx % q.size) as u64;
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&(head as u32).to_le_bytes());
            b[4..].copy_from_slice(&written.to_le_bytes());
            let _ = mmu.write(ue, &b);
            self.q.used_idx = self.q.used_idx.wrapping_add(1);
            let _ = mmu.write(q.device + 2, &self.q.used_idx.to_le_bytes());
            done += 1;
        }
        if done > 0 {
            let flags = rd16(mmu, q.driver);
            if flags & 1 == 0 {
                self.interrupt(lapic);
            }
        }
    }

    /// one request: returns the number of bytes written to the guest
    fn request(&mut self, mmu: &PhysMem, host: &mut dyn Disk, head: u16) -> u32 {
        let q = self.q;
        // the descriptor chain (through an indirect table if there is one)
        let mut chain: Vec<(u64, u32, bool)> = Vec::new();
        let rd_desc = |m: &PhysMem, a: u64| -> (u64, u32, u16, u16) {
            let mut b = [0u8; 16];
            let _ = m.read(a, &mut b);
            (
                u64::from_le_bytes(b[..8].try_into().unwrap()),
                u32::from_le_bytes(b[8..12].try_into().unwrap()),
                u16::from_le_bytes([b[12], b[13]]),
                u16::from_le_bytes([b[14], b[15]]),
            )
        };
        let mut i = head;
        for _ in 0..q.size {
            let (a, l, f, n) = rd_desc(mmu, q.desc + 16 * i as u64);
            if f & 4 != 0 {
                let cnt = (l / 16) as u16;
                let mut j = 0u16;
                for _ in 0..cnt {
                    let (a2, l2, f2, n2) = rd_desc(mmu, a + 16 * j as u64);
                    chain.push((a2, l2, f2 & 2 != 0));
                    if f2 & 1 == 0 {
                        break;
                    }
                    j = n2;
                }
                break;
            }
            chain.push((a, l, f & 2 != 0));
            if f & 1 == 0 {
                break;
            }
            i = n;
        }
        // header (16 device-readable bytes), data, status (the last device-writable byte)
        let mut hdr = [0u8; 16];
        let mut got = 0usize;
        let mut k = 0;
        while k < chain.len() && got < 16 && !chain[k].2 {
            let (a, l, _) = chain[k];
            let take = (16 - got).min(l as usize);
            let _ = mmu.read(a, &mut hdr[got..got + take]);
            got += take;
            if take < l as usize {
                chain[k] = (a + take as u64, l - take as u32, false);
                break;
            }
            k += 1;
        }
        let ty = u32::from_le_bytes(hdr[..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let (st_a, st_l, _) = match chain.last() {
            Some(&c) => c,
            None => return 0,
        };
        let status_addr = st_a + st_l as u64 - 1;
        let data: Vec<(u64, u32, bool)> = {
            let mut d: Vec<(u64, u32, bool)> = chain[k..].to_vec();
            if let Some(last) = d.last_mut() {
                last.1 -= 1;
            }
            d.into_iter().filter(|c| c.1 > 0).collect()
        };
        let mut status = 0u8;
        let mut written = 1u32;
        let mut off = sector * 512;
        match ty {
            0 => {
                for &(a, l, w) in &data {
                    if !w {
                        status = 1;
                        break;
                    }
                    let mut buf = vec![0u8; l as usize];
                    if !host.read(off, &mut buf) {
                        status = 1;
                        break;
                    }
                    let _ = mmu.write(a, &buf);
                    off += l as u64;
                    written += l;
                }
            }
            1 => {
                for &(a, l, _) in &data {
                    let mut buf = vec![0u8; l as usize];
                    let _ = mmu.read(a, &mut buf);
                    if !host.write(off, &buf) {
                        status = 1;
                        break;
                    }
                    off += l as u64;
                }
            }
            4 => host.flush(),
            8 => {
                if let Some(&(a, l, _)) = data.first() {
                    let id = b"tidemark-disk0\0\0\0\0\0\0";
                    let n = (l as usize).min(20);
                    let _ = mmu.write(a, &id[..n]);
                    written += n as u32;
                }
            }
            _ => status = 2,
        }
        let _ = mmu.write(status_addr, &[status]);
        written
    }
}
