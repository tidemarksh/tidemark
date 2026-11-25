//! The virtio SCSI host (virtio 1.2, 5.6) with one CD/DVD drive (target 0, LUN 0), for machines without SATA (the
//! AArch64 virt machine): what ArmVirtQemu (`OvmfPkg/VirtioScsiDxe`) and Linux (`virtio_scsi`, `sr`) drive. The drive
//! runs the CD/DVD command set the AHCI controller's drives run ([`crate::mmc`]).
//!
//! Queues: control, event, then one request queue. Commands that need no image are answered at once; a read of the
//! image is handed to the thread that holds the machine's files ([`VirtioScsi::take_reads`] under the machine's lock,
//! [`execute_read`] without, [`VirtioScsi::complete`] under it again), as the virtio disk's requests are.

use std::io;
use std::sync::Arc;

use super::{Event, Transport};
use crate::mmc::{BLOCK, CdDrive, MEDIUM_ERROR, Outcome};
use crate::{Disk, Msi, Signal};
use tm_memory::PhysMem;

const VIRTIO_SCSI: u16 = 8;
const QUEUES: usize = 3;
const REQUEST_QUEUE: usize = 2;
/// The CDB room in a request (virtio's default `cdb_size`), and the sense room in a response.
const CDB_SIZE: usize = 32;
const SENSE_SIZE: usize = 96;
/// The request header: LUN (8), tag (8), task attribute, priority, CRN (3), then the CDB.
const REQ_HEADER: usize = 19 + CDB_SIZE;
/// The response header: sense length (4), residual (4), status qualifier (2), status, response, then the sense.
const RESP_HEADER: usize = 12 + SENSE_SIZE;

/// Responses (virtio 1.2, 5.6.6.1).
const S_OK: u8 = 0;
const S_BAD_TARGET: u8 = 3;
/// SCSI status
const GOOD: u8 = 0;
const CHECK_CONDITION: u8 = 2;

/// A read of the image, to be run by [`execute_read`].
pub struct ScsiRead {
    /// which of the machine's CD/DVD drives (set by the machine when it takes the read)
    pub drive: usize,
    generation: u64,
    head: u16,
    resp: u64,
    pub lba: u64,
    pub blocks: u32,
    /// the guest's buffers (address, length)
    data: Vec<(u64, u32)>,
}

/// A read that was run.
pub struct ScsiDone {
    pub drive: usize,
    generation: u64,
    head: u16,
    resp: u64,
    bytes: u32,
    room: u32,
    ok: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioScsi {
    t: Transport,
    drive: CdDrive,
    /// reads asked for, not yet taken by the files thread
    #[serde(skip)]
    pending: Vec<ScsiRead>,
    #[serde(skip)]
    signal: Arc<Signal>,
}

impl VirtioScsi {
    /// A host with a drive holding an image of `bytes` (none: empty).
    pub fn new(image: Option<u64>, signal: Arc<Signal>, bar: u64) -> VirtioScsi {
        VirtioScsi {
            t: Transport::new(VIRTIO_SCSI, 0x01, 0x00, bar, 0, QUEUES, QUEUES + 1),
            drive: CdDrive::new(image.map(|b| b / BLOCK)),
            pending: Vec::new(),
            signal,
        }
    }

    /// Take a saved state (Suspend), keeping this host's signal to the files thread.
    pub fn restore(&mut self, mut saved: VirtioScsi) {
        saved.signal = self.signal.clone();
        *self = saved;
    }

    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        self.t.cfg_write(reg, size, v)
    }
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.t.describe(mem)
    }

    /// The configuration (virtio 1.2, 5.6.4): one request queue, one target, one LUN.
    fn devcfg(&self) -> [u8; 36] {
        let mut b = [0u8; 36];
        let put =
            |b: &mut [u8; 36], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut b, 0, 1); // num_queues
        put(&mut b, 4, 126); // seg_max
        put(&mut b, 8, 0x1_0000); // max_sectors
        put(&mut b, 12, 128); // cmd_per_lun
        put(&mut b, 16, 0); // event_info_size
        put(&mut b, 20, SENSE_SIZE as u32);
        put(&mut b, 24, CDB_SIZE as u32);
        // max_channel, max_target (28, 30: 0), max_lun (32: 0)
        b
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access belonged to the device. A notified request queue is served at once (what needs the image
    /// waits for the files thread).
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) => {
                match q as usize {
                    REQUEST_QUEUE => self.serve(mem, lapic),
                    // control queue: task management and asynchronous notification, answered as done
                    0 => self.control(mem, lapic),
                    _ => {}
                }
                true
            }
            Some(_) => true,
        }
    }

    /// Reads wait for the files thread.
    pub fn reads_idle(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn take_reads(&mut self) -> Vec<ScsiRead> {
        std::mem::take(&mut self.pending)
    }

    /// The control queue's requests: task management (TMF) and asynchronous notification queries, answered with
    /// FUNCTION COMPLETE / no events.
    fn control(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(head) = self.t.pop(mem, 0) {
            let chain = self.t.chain(mem, 0, head);
            let mut written = 0;
            if let Some(&(a, l, true)) = chain.iter().find(|c| c.2) {
                let zeros = vec![0u8; l as usize];
                let _ = mem.write(a, &zeros);
                written = l;
            }
            self.t.push_used(mem, 0, head, written);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, 0) {
            self.t.interrupt(0, lapic);
        }
    }

    /// The request queue's requests.
    fn serve(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut any = false;
        while let Some(head) = self.t.pop(mem, REQUEST_QUEUE) {
            let chain = self.t.chain(mem, REQUEST_QUEUE, head);
            // the device-readable header, then the device-writable response and data-in
            let mut req = [0u8; REQ_HEADER];
            let mut got = 0usize;
            let mut k = 0;
            while k < chain.len() && !chain[k].2 {
                let (a, l, _) = chain[k];
                let take = (REQ_HEADER - got).min(l as usize);
                let _ = mem.read(a, &mut req[got..got + take]);
                got += take;
                k += 1;
            }
            let writable: Vec<(u64, u32)> = chain[k..]
                .iter()
                .filter(|c| c.2)
                .map(|c| (c.0, c.1))
                .collect();
            // the response takes the first RESP_HEADER writable bytes; the data-in follows
            let Some(&(resp, rl)) = writable.first() else {
                self.t.push_used(mem, REQUEST_QUEUE, head, 0);
                any = true;
                continue;
            };
            let mut data: Vec<(u64, u32)> = Vec::new();
            if rl as usize > RESP_HEADER {
                data.push((resp + RESP_HEADER as u64, rl - RESP_HEADER as u32));
            }
            data.extend_from_slice(&writable[1..]);
            let room: u32 = data.iter().map(|d| d.1).sum();
            // LUN: 1, target, then the LUN in SAM's flat form; only target 0, LUN 0 is there
            let lun = &req[0..8];
            if lun[0] != 1 || lun[1] != 0 || (lun[2] & 0x3f) != 0 || lun[3] != 0 {
                write_response(mem, resp, S_BAD_TARGET, GOOD, 0, room, None);
                self.t
                    .push_used(mem, REQUEST_QUEUE, head, RESP_HEADER as u32);
                any = true;
                continue;
            }
            let mut cdb = [0u8; 16];
            cdb.copy_from_slice(&req[19..35]);
            match self.drive.command(&cdb) {
                Outcome::Data(d) => {
                    let n = write_data(mem, &data, &d);
                    write_response(mem, resp, S_OK, GOOD, 0, room - n, None);
                    self.t
                        .push_used(mem, REQUEST_QUEUE, head, RESP_HEADER as u32 + n);
                }
                Outcome::Done => {
                    write_response(mem, resp, S_OK, GOOD, 0, room, None);
                    self.t
                        .push_used(mem, REQUEST_QUEUE, head, RESP_HEADER as u32);
                }
                Outcome::Error(s) => {
                    self.drive.set_sense(s);
                    let sense = self.drive.sense_data();
                    self.drive.clear_sense();
                    write_response(mem, resp, S_OK, CHECK_CONDITION, 0, room, Some(&sense));
                    self.t
                        .push_used(mem, REQUEST_QUEUE, head, RESP_HEADER as u32);
                }
                Outcome::Read { lba, blocks } => {
                    self.pending.push(ScsiRead {
                        drive: 0,
                        generation: self.t.generation,
                        head,
                        resp,
                        lba,
                        blocks,
                        data,
                    });
                    self.signal.raise();
                    continue;
                }
            }
            any = true;
        }
        if any && self.t.wants_interrupt(mem, REQUEST_QUEUE) {
            self.t.interrupt(REQUEST_QUEUE, lapic);
        }
    }

    /// Finish reads that were run (under the machine's lock).
    pub fn complete(&mut self, mem: &PhysMem, done: &[ScsiDone], lapic: &mut dyn Msi) {
        let mut any = false;
        let generation = self.t.generation;
        for d in done.iter().filter(|d| d.generation == generation) {
            if d.ok {
                write_response(mem, d.resp, S_OK, GOOD, 0, d.room - d.bytes, None);
                self.t
                    .push_used(mem, REQUEST_QUEUE, d.head, RESP_HEADER as u32 + d.bytes);
            } else {
                self.drive.set_sense(MEDIUM_ERROR);
                let sense = self.drive.sense_data();
                self.drive.clear_sense();
                write_response(mem, d.resp, S_OK, CHECK_CONDITION, 0, d.room, Some(&sense));
                self.t
                    .push_used(mem, REQUEST_QUEUE, d.head, RESP_HEADER as u32);
            }
            any = true;
        }
        if any && self.t.wants_interrupt(mem, REQUEST_QUEUE) {
            self.t.interrupt(REQUEST_QUEUE, lapic);
        }
    }
}

impl crate::CdJob for ScsiRead {
    type Done = ScsiDone;
    fn drive(&self) -> usize {
        self.drive
    }
    fn run(&self, mem: &PhysMem, image: &mut dyn Disk) -> (ScsiDone, Option<io::Error>) {
        execute_read(self, mem, image)
    }
}

/// Write a response header (and the sense, if any).
fn write_response(
    mem: &PhysMem,
    at: u64,
    response: u8,
    status: u8,
    qualifier: u16,
    residual: u32,
    sense: Option<&[u8]>,
) {
    let mut r = [0u8; 12];
    let len = sense.map_or(0, |s| s.len() as u32);
    r[0..4].copy_from_slice(&len.to_le_bytes());
    r[4..8].copy_from_slice(&residual.to_le_bytes());
    r[8..10].copy_from_slice(&qualifier.to_le_bytes());
    r[10] = status;
    r[11] = response;
    let _ = mem.write(at, &r);
    if let Some(s) = sense {
        let _ = mem.write(at + 12, s);
    }
}

/// Write `d` into the guest's buffers; the bytes written.
fn write_data(mem: &PhysMem, bufs: &[(u64, u32)], d: &[u8]) -> u32 {
    let mut at = 0usize;
    for &(a, l) in bufs {
        if at >= d.len() {
            break;
        }
        let n = (l as usize).min(d.len() - at);
        let _ = mem.write(a, &d[at..at + n]);
        at += n;
    }
    at as u32
}

/// Run a read against the drive's image (without the machine's lock).
pub fn execute_read(
    r: &ScsiRead,
    mem: &PhysMem,
    image: &mut dyn Disk,
) -> (ScsiDone, Option<io::Error>) {
    let room: u32 = r.data.iter().map(|d| d.1).sum();
    let mut done = ScsiDone {
        drive: r.drive,
        generation: r.generation,
        head: r.head,
        resp: r.resp,
        bytes: 0,
        room,
        ok: true,
    };
    let mut offset = r.lba * BLOCK;
    let mut left = (r.blocks as u64 * BLOCK).min(room as u64);
    let mut buf = Vec::new();
    for &(addr, len) in &r.data {
        if left == 0 {
            break;
        }
        let n = (len as u64).min(left) as usize;
        buf.resize(n, 0);
        if let Err(e) = image.read(offset, &mut buf) {
            done.ok = false;
            return (done, Some(e));
        }
        let _ = mem.write(addr, &buf);
        offset += n as u64;
        left -= n as u64;
        done.bytes += n as u32;
    }
    (done, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoMsi;
    impl Msi for NoMsi {
        fn msi(&mut self, _: u32, _: u32) {}
    }

    /// An image whose every byte is its block number's low byte.
    struct Blocks;
    impl Disk for Blocks {
        fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            for (k, b) in buf.iter_mut().enumerate() {
                *b = ((offset + k as u64) / BLOCK) as u8;
            }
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

    /// A driver as Linux's: the request queue set up, then INQUIRY (answered at once), READ CAPACITY, a READ(10)
    /// served by the files thread, and a command to another LUN (a bad target).
    #[test]
    fn a_cd_drive_behind_virtio_scsi() {
        let mem = PhysMem::flat(1 << 20);
        let signal = Arc::new(Signal::default());
        let mut d = VirtioScsi::new(
            Some(100 * BLOCK),
            signal.clone(),
            super::super::BAR0_DEFAULT,
        );
        d.cfg_write(0x10, 4, 0xc000_0000);
        d.cfg_write(0x04, 2, 0x06);
        let bar = 0xc000_0000u64;
        let w = |d: &mut VirtioScsi, off: u64, size: u32, v: u64, mem: &PhysMem| {
            assert!(d.mmio_write(bar + off, size, v, mem, &mut NoMsi))
        };
        w(&mut d, 0x14, 1, 1 | 2, &mem);
        // VIRTIO_F_VERSION_1 (bit 32)
        w(&mut d, 0x08, 4, 1, &mem);
        w(&mut d, 0x0c, 4, 1, &mem);
        w(&mut d, 0x14, 1, 1 | 2 | 8, &mem);
        // the device's configuration: one request queue, cdb_size 32
        assert_eq!(d.mmio_read(bar + 0x2000, 4), Some(1));
        assert_eq!(d.mmio_read(bar + 0x2000 + 24, 4), Some(32));
        let (desc, avail, used) = (0x1000u64, 0x2000u64, 0x3000u64);
        w(&mut d, 0x16, 2, REQUEST_QUEUE as u64, &mem);
        for (off, a) in [(0x20, desc), (0x28, avail), (0x30, used)] {
            w(&mut d, off, 4, a, &mem);
            w(&mut d, off + 4, 4, 0, &mem);
        }
        w(&mut d, 0x1c, 2, 1, &mem);
        w(&mut d, 0x14, 1, 1 | 2 | 8 | 4, &mem);
        let put = |at: u64, b: &[u8]| mem.write(at, b).unwrap();
        let descriptor = |a: u64, l: u32, flags: u16, next: u16| {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&a.to_le_bytes());
            b[8..12].copy_from_slice(&l.to_le_bytes());
            b[12..14].copy_from_slice(&flags.to_le_bytes());
            b[14..16].copy_from_slice(&next.to_le_bytes());
            b
        };
        // request n: header at 0x4000, response at 0x5000, data at 0x6000 (4096 bytes)
        let mut n = 0u16;
        let mut issue = |d: &mut VirtioScsi, lun: [u8; 8], cdb: &[u8]| {
            let mut req = [0u8; REQ_HEADER];
            req[..8].copy_from_slice(&lun);
            req[19..19 + cdb.len()].copy_from_slice(cdb);
            put(0x4000, &req);
            put(0x5000, &[0xee; RESP_HEADER]);
            put(0x6000, &[0; 4096]);
            put(desc, &descriptor(0x4000, REQ_HEADER as u32, 1, 1));
            put(desc + 16, &descriptor(0x5000, RESP_HEADER as u32, 1 | 2, 2));
            put(desc + 32, &descriptor(0x6000, 4096, 2, 0));
            put(avail + 4 + 2 * n as u64, &0u16.to_le_bytes());
            n += 1;
            put(avail + 2, &n.to_le_bytes());
            w(
                d,
                0x3000 + REQUEST_QUEUE as u64 * 4,
                2,
                REQUEST_QUEUE as u64,
                &mem,
            );
        };
        let used_idx = |mem: &PhysMem| {
            let mut b = [0u8; 2];
            mem.read(used + 2, &mut b).unwrap();
            u16::from_le_bytes(b)
        };
        let lun0 = [1, 0, 0x40, 0, 0, 0, 0, 0];
        // INQUIRY: a CD/DVD drive
        issue(&mut d, lun0, &[0x12, 0, 0, 0, 36, 0]);
        assert_eq!(used_idx(&mem), 1, "{}", d.describe(&mem));
        let mut b = [0u8; 12];
        mem.read(0x5000, &mut b).unwrap();
        assert_eq!((b[10], b[11]), (GOOD, S_OK));
        let mut inq = [0u8; 36];
        mem.read(0x6000, &mut inq).unwrap();
        assert_eq!(inq[0], 0x05);
        assert_eq!(&inq[8..16], b"TIDEMARK");
        // READ CAPACITY (10): the last block, 2048-byte blocks
        issue(&mut d, lun0, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut cap = [0u8; 8];
        mem.read(0x6000, &mut cap).unwrap();
        assert_eq!(u32::from_be_bytes(cap[..4].try_into().unwrap()), 99);
        assert_eq!(u32::from_be_bytes(cap[4..].try_into().unwrap()), 2048);
        // READ (10) of blocks 7 and 8: for the files thread
        issue(&mut d, lun0, &[0x28, 0, 0, 0, 0, 7, 0, 0, 2, 0]);
        assert_eq!(used_idx(&mem), 2, "the read waits");
        assert!(signal.wait(std::time::Duration::ZERO));
        let reads = d.take_reads();
        assert_eq!((reads[0].lba, reads[0].blocks), (7, 2));
        let (done, err) = execute_read(&reads[0], &mem, &mut Blocks);
        assert!(err.is_none());
        d.complete(&mem, &[done], &mut NoMsi);
        assert_eq!(used_idx(&mem), 3);
        let mut data = [0u8; 4096];
        mem.read(0x6000, &mut data).unwrap();
        assert!(data[..2048].iter().all(|b| *b == 7) && data[2048..].iter().all(|b| *b == 8));
        mem.read(0x5000, &mut b).unwrap();
        assert_eq!(
            u32::from_le_bytes(b[4..8].try_into().unwrap()),
            0,
            "no residual"
        );
        // another LUN: a bad target
        issue(&mut d, [1, 0, 0x40, 1, 0, 0, 0, 0], &[0x00, 0, 0, 0, 0, 0]);
        mem.read(0x5000, &mut b).unwrap();
        assert_eq!(b[11], S_BAD_TARGET);
    }
}
