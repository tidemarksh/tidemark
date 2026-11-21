//! virtio 1.x block device on PCI (modern interface), one split virtqueue, MSI-X.
//!
//! The device does not run requests itself. A queue notification raises its [`Signal`]; the thread that serves the
//! disk takes the requests ([`VirtioBlk::take_requests`], under the machine's lock), runs them against the disk image
//! without the lock ([`execute`]), and hands back what it did ([`VirtioBlk::complete`], under the lock again). The
//! processors go on running meanwhile, as they would with a real disk.

use std::io;
use std::sync::Arc;

use crate::{Disk, Msi, Signal};
use tm_memory::PhysMem;

/// Where the first disk's BAR is placed before the firmware places it (inside the 32-bit PCI window): a kernel started
/// directly finds the disks there. Disk k's is `BAR_SIZE` x k above.
pub const BAR0_DEFAULT: u64 = 0xc000_0000;
pub const BAR_SIZE: u64 = 0x8000;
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
const F_RO: u64 = 1 << 5;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;
const F_DISCARD: u64 = 1 << 13;
const F_WRITE_ZEROES: u64 = 1 << 14;
const F_INDIRECT: u64 = 1 << 28;
const F_VERSION_1: u64 = 1 << 32;
const FEATURES: u64 =
    F_SEG_MAX | F_BLK_SIZE | F_FLUSH | F_DISCARD | F_WRITE_ZEROES | F_INDIRECT | F_VERSION_1;

const SEG_MAX: u32 = 126;
/// The most sectors one discard or write-zeroes range may have, and the most ranges in one request.
const MAX_RANGE_SECTORS: u32 = 1 << 22;
const MAX_RANGES: u32 = 32;
/// Discards are best aligned to the image's clusters (64 KiB): a part of a cluster takes its room anyway.
const DISCARD_ALIGNMENT_SECTORS: u32 = 128;

/// Request types (virtio 1.2, 5.2.6).
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const T_DISCARD: u32 = 11;
const T_WRITE_ZEROES: u32 = 13;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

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

impl Queue {
    /// After a reset: the size is the largest the device has (a driver may write a smaller one, or keep it, as
    /// EDK2's does), no interrupt vector.
    fn new() -> Queue {
        Queue {
            size: QSIZE_MAX,
            msix: 0xffff,
            ..Default::default()
        }
    }
}

pub struct VirtioBlk {
    cfg: [u8; 256],
    bar: u64,
    read_only: bool,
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
    /// raised when the driver notifies the queue
    signal: Arc<Signal>,
    /// counts resets: a request taken before a reset is not completed after it
    generation: u64,
}

/// A request taken from the queue, to be run by [`execute`].
pub struct Request {
    generation: u64,
    head: u16,
    kind: u32,
    sector: u64,
    /// the data buffers: (guest address, length, written by the device)
    data: Vec<(u64, u32, bool)>,
    /// where the status byte goes (0: the chain has no room for it)
    status_addr: u64,
    /// the disk is read only: writes are refused
    read_only: bool,
}

/// A request that was run: what the used ring is told.
pub struct Done {
    generation: u64,
    head: u16,
    /// bytes the device wrote into the request's buffers (the status byte included)
    written: u32,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

impl VirtioBlk {
    /// A disk of `disk_bytes`, its BAR at `bar` until the guest moves it, read only or not; `signal` is raised when
    /// the driver has requests for it.
    pub fn new(disk_bytes: u64, signal: Arc<Signal>, bar: u64, read_only: bool) -> VirtioBlk {
        let mut c = [0u8; 256];
        put16(&mut c, 0x00, 0x1af4);
        put16(&mut c, 0x02, 0x1042);
        put16(&mut c, 0x06, 0x0010); // capability list
        c[0x08] = 1; // revision
        c[0x0a] = 0x80; // subclass: other mass storage
        c[0x0b] = 0x01; // class: mass storage
        put32(&mut c, 0x10, bar as u32 | 0x4); // 64-bit memory BAR
        put32(&mut c, 0x14, (bar >> 32) as u32);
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
            bar,
            read_only,
            sectors: disk_bytes / 512,
            dev_feat_sel: 0,
            drv_feat_sel: 0,
            drv_features: 0,
            status: 0,
            config_msix: 0xffff,
            qsel: 0,
            q: Queue::new(),
            isr: 0,
            msix: [[0, 0, 0, 1]; NVEC],
            signal,
            generation: 0,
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
    /// What the device offers: a read-only disk says so, and takes no discards or zeroing.
    fn features(&self) -> u64 {
        if self.read_only {
            (FEATURES & !(F_DISCARD | F_WRITE_ZEROES)) | F_RO
        } else {
            FEATURES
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
        put32(&mut b, 0x24, MAX_RANGE_SECTORS);
        put32(&mut b, 0x28, MAX_RANGES);
        put32(&mut b, 0x2c, DISCARD_ALIGNMENT_SECTORS);
        put32(&mut b, 0x30, MAX_RANGE_SECTORS);
        put32(&mut b, 0x34, MAX_RANGES);
        // write_zeroes_may_unmap
        b[0x38] = 1;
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
                let f = self.features();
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
                    put16(&mut b, 0x18, q.size);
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
                        && (self.drv_features & !self.features() != 0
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
                    self.signal.raise();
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
        self.q = Queue::new();
        self.isr = 0;
        self.generation += 1;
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

    /// Take the requests the driver made available (under the machine's lock).
    pub fn take_requests(&mut self, mmu: &PhysMem) -> Vec<Request> {
        if self.status & 4 == 0 || self.q.enable == 0 || self.q.size == 0 {
            return Vec::new();
        }
        let q = self.q;
        let mut taken = Vec::new();
        // (at most one ring's worth: a driver that keeps the ring full is served in turns)
        for _ in 0..q.size {
            let avail = rd16(mmu, q.driver + 2);
            if self.q.last_avail == avail {
                break;
            }
            let head = rd16(mmu, q.driver + 4 + 2 * (self.q.last_avail % q.size) as u64);
            self.q.last_avail = self.q.last_avail.wrapping_add(1);
            taken.push(self.parse(mmu, head));
        }
        taken
    }

    /// Put requests that were run into the used ring, and interrupt the driver (under the machine's lock).
    pub fn complete(&mut self, mmu: &PhysMem, done: &[Done], lapic: &mut dyn Msi) {
        let q = self.q;
        let mut any = false;
        for d in done.iter().filter(|d| d.generation == self.generation) {
            let entry = q.device + 4 + 8 * (self.q.used_idx % q.size) as u64;
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&(d.head as u32).to_le_bytes());
            b[4..].copy_from_slice(&d.written.to_le_bytes());
            let _ = mmu.write(entry, &b);
            self.q.used_idx = self.q.used_idx.wrapping_add(1);
            let _ = mmu.write(q.device + 2, &self.q.used_idx.to_le_bytes());
            any = true;
        }
        if any && rd16(mmu, q.driver) & 1 == 0 {
            self.interrupt(lapic);
        }
    }

    /// A request's descriptor chain: its header, data buffers and status byte.
    fn parse(&self, mmu: &PhysMem, head: u16) -> Request {
        let q = self.q;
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
        let status_addr = match chain.last() {
            Some(&(a, l, true)) if l > 0 && k < chain.len() => a + l as u64 - 1,
            _ => 0,
        };
        let mut data: Vec<(u64, u32, bool)> = chain[k.min(chain.len())..].to_vec();
        if status_addr != 0 {
            if let Some(last) = data.last_mut() {
                last.1 -= 1;
            }
        }
        data.retain(|c| c.1 > 0);
        Request {
            generation: self.generation,
            head,
            kind: u32::from_le_bytes(hdr[..4].try_into().unwrap()),
            sector: u64::from_le_bytes(hdr[8..16].try_into().unwrap()),
            data,
            status_addr,
            read_only: self.read_only,
        }
    }
}

fn rd16(m: &PhysMem, a: u64) -> u16 {
    let mut b = [0u8; 2];
    let _ = m.read(a, &mut b);
    u16::from_le_bytes(b)
}

/// Run a request against the disk (without the machine's lock): its data goes to or from guest RAM, and its status
/// byte is written. An error of the disk is returned besides (the guest sees an I/O error).
pub fn execute(req: &Request, mmu: &PhysMem, disk: &mut dyn Disk) -> (Done, Option<io::Error>) {
    let mut written = 0u32;
    let mut failure = None;
    let status = if got_header(req) {
        let mut run = || -> io::Result<u8> {
            let mut off = req.sector * 512;
            if req.read_only && matches!(req.kind, T_OUT | T_DISCARD | T_WRITE_ZEROES) {
                return Ok(S_IOERR);
            }
            match req.kind {
                T_IN => {
                    for &(a, l, device_writes) in &req.data {
                        if !device_writes {
                            return Ok(S_IOERR);
                        }
                        let mut buf = vec![0u8; l as usize];
                        disk.read(off, &mut buf)?;
                        let _ = mmu.write(a, &buf);
                        off += l as u64;
                        written += l;
                    }
                    Ok(S_OK)
                }
                T_OUT => {
                    for &(a, l, _) in &req.data {
                        let mut buf = vec![0u8; l as usize];
                        let _ = mmu.read(a, &mut buf);
                        disk.write(off, &buf)?;
                        off += l as u64;
                    }
                    Ok(S_OK)
                }
                T_FLUSH => {
                    disk.flush()?;
                    Ok(S_OK)
                }
                T_GET_ID => {
                    if let Some(&(a, l, true)) = req.data.first() {
                        let id = b"tidemark-disk0\0\0\0\0\0\0";
                        let n = (l as usize).min(20);
                        let _ = mmu.write(a, &id[..n]);
                        written += n as u32;
                    }
                    Ok(S_OK)
                }
                T_DISCARD | T_WRITE_ZEROES => {
                    // the ranges: 16 bytes each (sector, sectors, flags)
                    let mut raw = Vec::new();
                    for &(a, l, _) in &req.data {
                        let mut buf = vec![0u8; l as usize];
                        let _ = mmu.read(a, &mut buf);
                        raw.extend_from_slice(&buf);
                    }
                    if raw.len() % 16 != 0 || raw.len() / 16 > MAX_RANGES as usize {
                        return Ok(S_UNSUPP);
                    }
                    for r in raw.chunks_exact(16) {
                        let sector = u64::from_le_bytes(r[..8].try_into().unwrap());
                        let sectors = u32::from_le_bytes(r[8..12].try_into().unwrap());
                        let flags = u32::from_le_bytes(r[12..16].try_into().unwrap());
                        if sectors > MAX_RANGE_SECTORS
                            || (req.kind == T_DISCARD && flags != 0)
                            || flags & !1 != 0
                        {
                            return Ok(S_UNSUPP);
                        }
                        let (at, len) = (sector * 512, sectors as u64 * 512);
                        if req.kind == T_DISCARD {
                            disk.discard(at, len)?;
                        } else {
                            disk.write_zeroes(at, len, flags & 1 != 0)?;
                        }
                    }
                    Ok(S_OK)
                }
                _ => Ok(S_UNSUPP),
            }
        };
        match run() {
            Ok(status) => status,
            Err(e) => {
                failure = Some(e);
                S_IOERR
            }
        }
    } else {
        S_IOERR
    };
    if req.status_addr != 0 {
        let _ = mmu.write(req.status_addr, &[status]);
        written += 1;
    }
    (
        Done {
            generation: req.generation,
            head: req.head,
            written,
        },
        failure,
    )
}

/// A request with no room for its status byte is not run.
fn got_header(req: &Request) -> bool {
    req.status_addr != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoMsi;
    impl Msi for NoMsi {
        fn msi(&mut self, _: u32, _: u32) {}
    }

    /// A driver that keeps the queue's size as the device gives it (EDK2's virtio 1.0 driver does: it only reads
    /// it), and polls the used ring: its read is taken and completed.
    #[test]
    fn a_driver_that_keeps_the_queue_size() {
        let mem = PhysMem::flat(1 << 20);
        let mut d = VirtioBlk::new(1 << 20, Arc::new(Signal::default()), BAR0_DEFAULT, false);
        d.cfg_write(0x10, 4, 0xc000_0000);
        d.cfg_write(0x04, 2, 0x06);
        let bar = d.bar;
        let w = |d: &mut VirtioBlk, off: u64, size: u32, v: u64| {
            assert!(d.mmio_write(bar + off, size, v, &mut NoMsi))
        };
        w(&mut d, 0x14, 1, 1 | 2);
        w(&mut d, 0x08, 4, 1);
        w(&mut d, 0x0c, 4, 1);
        w(&mut d, 0x14, 1, 1 | 2 | 8);
        w(&mut d, 0x16, 2, 0);
        assert_eq!(d.mmio_read(bar + 0x18, 2), Some(QSIZE_MAX as u64));
        let (desc, avail, used) = (0x1000u64, 0x2000u64, 0x3000u64);
        for (off, a) in [(0x20, desc), (0x28, avail), (0x30, used)] {
            w(&mut d, off, 4, a);
            w(&mut d, off + 4, 4, 0);
        }
        w(&mut d, 0x1c, 2, 1);
        w(&mut d, 0x14, 1, 1 | 2 | 8 | 4);
        // a read of sector 0: header at 0x4000, 512 bytes at 0x5000, status at 0x6000
        let put = |at: u64, b: &[u8]| mem.write(at, b).unwrap();
        let descriptor = |a: u64, l: u32, flags: u16, next: u16| {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&a.to_le_bytes());
            b[8..12].copy_from_slice(&l.to_le_bytes());
            b[12..14].copy_from_slice(&flags.to_le_bytes());
            b[14..16].copy_from_slice(&next.to_le_bytes());
            b
        };
        put(0x4000, &[0; 16]);
        put(desc, &descriptor(0x4000, 16, 1, 1));
        put(desc + 16, &descriptor(0x5000, 512, 1 | 2, 2));
        put(desc + 32, &descriptor(0x6000, 1, 2, 0));
        put(avail + 4, &0u16.to_le_bytes());
        put(avail + 2, &1u16.to_le_bytes());
        put(0x6000, &[0xff]);
        let reqs = d.take_requests(&mem);
        assert_eq!(reqs.len(), 1);
        struct Zero;
        impl Disk for Zero {
            fn read(&mut self, _: u64, buf: &mut [u8]) -> io::Result<()> {
                buf.fill(0x5a);
                Ok(())
            }
            fn write(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn write_zeroes(&mut self, _: u64, _: u64, _: bool) -> io::Result<()> {
                Ok(())
            }
            fn discard(&mut self, _: u64, _: u64) -> io::Result<()> {
                Ok(())
            }
        }
        let (done, failure) = execute(&reqs[0], &mem, &mut Zero);
        assert!(failure.is_none());
        d.complete(&mem, &[done], &mut NoMsi);
        let mut b = [0u8; 2];
        mem.read(used + 2, &mut b).unwrap();
        assert_eq!(u16::from_le_bytes(b), 1, "the used ring moved");
        mem.read(0x6000, &mut b[..1]).unwrap();
        assert_eq!(b[0], S_OK);
        mem.read(0x5000, &mut b).unwrap();
        assert_eq!(b, [0x5a, 0x5a]);
    }
}
