//! The virtio block device (virtio 1.2, 5.2): one queue.
//!
//! The device does not run requests itself. A queue notification raises its [`Signal`]; the thread that serves the
//! disk takes the requests ([`VirtioBlk::take_requests`], under the machine's lock), runs them against the disk image
//! without the lock ([`execute`]), and hands back what it did ([`VirtioBlk::complete`], under the lock again). The
//! processors go on running meanwhile, as they would with a real disk.

use std::io;
use std::sync::Arc;

use super::{Event, Transport};
use crate::{Disk, Msi, Signal};
use tm_memory::PhysMem;

const F_SEG_MAX: u64 = 1 << 2;
const F_RO: u64 = 1 << 5;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;
const F_DISCARD: u64 = 1 << 13;
const F_WRITE_ZEROES: u64 = 1 << 14;
const F_INDIRECT: u64 = 1 << 28;
const FEATURES: u64 = F_SEG_MAX | F_BLK_SIZE | F_FLUSH | F_DISCARD | F_WRITE_ZEROES | F_INDIRECT;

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

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioBlk {
    t: Transport,
    read_only: bool,
    sectors: u64,
    /// raised when the driver notifies the queue
    #[serde(skip)]
    signal: Arc<Signal>,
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

impl VirtioBlk {
    /// Take a saved state (Suspend), keeping this disk's signal to the thread that serves it.
    pub fn restore(&mut self, mut saved: VirtioBlk) {
        saved.signal = self.signal.clone();
        *self = saved;
    }

    /// A disk of `disk_bytes`, its BAR at `bar` until the guest moves it, read only or not; `signal` is raised when
    /// the driver has requests for it.
    pub fn new(disk_bytes: u64, signal: Arc<Signal>, bar: u64, read_only: bool) -> VirtioBlk {
        // (a read-only disk says so, and takes no discards or zeroing)
        let features = if read_only {
            (FEATURES & !(F_DISCARD | F_WRITE_ZEROES)) | F_RO
        } else {
            FEATURES
        };
        VirtioBlk {
            t: Transport::new(2, 0x01, 0x80, bar, features, 1, 2),
            read_only,
            sectors: disk_bytes / 512,
            signal,
        }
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

    fn devcfg(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        let put32 =
            |b: &mut [u8; 64], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        b[0..8].copy_from_slice(&self.sectors.to_le_bytes());
        put32(&mut b, 0x0c, SEG_MAX);
        put32(&mut b, 0x14, 512);
        b[0x22..0x24].copy_from_slice(&1u16.to_le_bytes());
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
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access belonged to the device.
    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64, _lapic: &mut dyn Msi) -> bool {
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(0)) => {
                self.signal.raise();
                true
            }
            Some(_) => true,
        }
    }

    /// Take the requests the driver made available (under the machine's lock).
    /// The driver made requests the thread that serves the disk has not taken.
    pub fn has_requests(&self, mem: &PhysMem) -> bool {
        self.t.has_available(mem, 0)
    }

    pub fn take_requests(&mut self, mem: &PhysMem) -> Vec<Request> {
        let mut taken = Vec::new();
        // (at most one ring's worth: a driver that keeps the ring full is served in turns)
        for _ in 0..self.t.queues[0].size {
            let Some(head) = self.t.pop(mem, 0) else {
                break;
            };
            taken.push(self.parse(mem, head));
        }
        taken
    }

    /// Put requests that were run into the used ring, and interrupt the driver (under the machine's lock).
    pub fn complete(&mut self, mem: &PhysMem, done: &[Done], lapic: &mut dyn Msi) {
        let mut any = false;
        let generation = self.t.generation;
        for d in done.iter().filter(|d| d.generation == generation) {
            self.t.push_used(mem, 0, d.head, d.written);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, 0) {
            self.t.interrupt(0, lapic);
        }
    }

    /// A request's descriptor chain: its header, data buffers and status byte.
    fn parse(&self, mem: &PhysMem, head: u16) -> Request {
        let mut chain = self.t.chain(mem, 0, head);
        // header (16 device-readable bytes), data, status (the last device-writable byte)
        let mut hdr = [0u8; 16];
        let mut got = 0usize;
        let mut k = 0;
        while k < chain.len() && got < 16 && !chain[k].2 {
            let (a, l, _) = chain[k];
            let take = (16 - got).min(l as usize);
            let _ = mem.read(a, &mut hdr[got..got + take]);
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
        if status_addr != 0
            && let Some(last) = data.last_mut()
        {
            last.1 -= 1;
        }
        data.retain(|c| c.1 > 0);
        Request {
            generation: self.t.generation,
            head,
            kind: u32::from_le_bytes(hdr[..4].try_into().unwrap()),
            sector: u64::from_le_bytes(hdr[8..16].try_into().unwrap()),
            data,
            status_addr,
            read_only: self.read_only,
        }
    }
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
                    for r in raw.as_chunks::<16>().0 {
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
        let mut d = VirtioBlk::new(
            1 << 20,
            Arc::new(Signal::default()),
            super::super::BAR0_DEFAULT,
            false,
        );
        d.cfg_write(0x10, 4, 0xc000_0000);
        d.cfg_write(0x04, 2, 0x06);
        let bar = 0xc000_0000u64;
        let w = |d: &mut VirtioBlk, off: u64, size: u32, v: u64| {
            assert!(d.mmio_write(bar + off, size, v, &mut NoMsi))
        };
        w(&mut d, 0x14, 1, 1 | 2);
        w(&mut d, 0x08, 4, 1);
        w(&mut d, 0x0c, 4, 1);
        w(&mut d, 0x14, 1, 1 | 2 | 8);
        w(&mut d, 0x16, 2, 0);
        assert_eq!(
            d.mmio_read(bar + 0x18, 2),
            Some(super::super::QSIZE_MAX as u64)
        );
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
        // without MSI-X, the completion raised INTA; reading the ISR takes it down
        assert!(d.intx());
        assert_eq!(d.mmio_read(bar + 0x1000, 1), Some(1));
        assert!(!d.intx());
        // INTx disabled in the command register: the line stays down
        d.cfg_write(0x04, 2, 0x406);
        put(avail + 4 + 2, &0u16.to_le_bytes());
        put(avail + 2, &2u16.to_le_bytes());
        let reqs = d.take_requests(&mem);
        let (done, _) = execute(&reqs[0], &mem, &mut Zero);
        d.complete(&mem, &[done], &mut NoMsi);
        assert!(!d.intx());
    }
}
