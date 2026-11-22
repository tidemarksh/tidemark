use super::*;
use crate::ReadOnlyDisk;

struct Sink(Vec<(u32, u32)>);
impl Msi for Sink {
    fn msi(&mut self, addr: u32, data: u32) {
        self.0.push((addr, data));
    }
}

const ABAR: u64 = 0xc000_0000;
const CLB: u64 = 0x1_0000;
const FB: u64 = 0x1_1000;
const TABLE: u64 = 0x1_2000;
const BUF: u64 = 0x2_0000;

struct Driver {
    hba: Ahci,
    mem: PhysMem,
    irq: Sink,
}

impl Driver {
    /// A driver sets the controller up as OVMF and Linux do: memory space, MSI, the port's lists, FIS receive, start.
    fn new(drives: &[Option<u64>]) -> Driver {
        let mut hba = Ahci::new(drives, ABAR, Arc::new(Signal::default()));
        hba.cfg_write(0x04, 2, 0x06);
        hba.cfg_write((MSI_CAP + 4) as u32, 4, 0xfee0_0000);
        hba.cfg_write((MSI_CAP + 12) as u32, 2, 0x41);
        hba.cfg_write((MSI_CAP + 2) as u32, 2, 1);
        let mut d = Driver {
            hba,
            mem: PhysMem::flat(1 << 20),
            irq: Sink(Vec::new()),
        };
        d.w(GHC, GHC_AE | GHC_IE);
        d.w(0x100 + PX_CLB, CLB as u32);
        d.w(0x100 + PX_FB, FB as u32);
        d.w(0x100 + PX_IE, 0xffff_ffff);
        d.w(0x100 + PX_CMD, CMD_FRE | CMD_SUD | CMD_POD);
        d.w(0x100 + PX_CMD, CMD_FRE | CMD_SUD | CMD_POD | CMD_ST);
        d
    }
    fn w(&mut self, off: u64, v: u32) {
        let Driver { hba, mem, irq } = self;
        assert!(hba.mmio_write(ABAR + off, 4, v as u64, mem, irq));
    }
    fn r(&mut self, off: u64) -> u32 {
        self.hba.mmio_read(ABAR + off, 4).unwrap() as u32
    }
    /// Issue a command in slot 0 (a packet command if `cdb`), with one buffer of `len` bytes.
    fn issue(&mut self, command: u8, cdb: Option<&[u8]>, len: u32) {
        let mut h = [0u8; 32];
        let dw0: u32 = 5 | ((cdb.is_some() as u32) << 5) | (1 << 16);
        h[0..4].copy_from_slice(&dw0.to_le_bytes());
        h[8..16].copy_from_slice(&TABLE.to_le_bytes());
        self.mem.write(CLB, &h).unwrap();
        let mut t = [0u8; 0x90];
        t[0] = 0x27;
        t[1] = 0x80;
        t[2] = command;
        if let Some(c) = cdb {
            t[0x40..0x40 + c.len()].copy_from_slice(c);
        }
        t[0x80..0x88].copy_from_slice(&BUF.to_le_bytes());
        t[0x8c..0x90].copy_from_slice(&(len - 1).to_le_bytes());
        self.mem.write(TABLE, &t).unwrap();
        self.mem.write(BUF, &vec![0xee; len as usize]).unwrap();
        self.w(0x100 + PX_CI, 1);
    }
    fn read(&self, at: u64, len: usize) -> Vec<u8> {
        let mut b = vec![0u8; len];
        self.mem.read(at, &mut b).unwrap();
        b
    }
    fn prdbc(&self) -> u32 {
        u32::from_le_bytes(self.read(CLB + 4, 4).try_into().unwrap())
    }
}

#[test]
fn the_controller_and_drive_identify_themselves() {
    let mut d = Driver::new(&[Some(4 << 20)]);
    assert_eq!(d.r(PI), 0x3f);
    assert_eq!(d.r(0x100 + PX_SIG), SIG_ATAPI);
    assert_eq!(d.r(0x100 + PX_SSTS), 0x113);
    assert_eq!(d.r(0x180 + PX_SSTS), 0, "no drive on port 1");
    d.issue(0xa1, None, 512);
    assert_eq!(d.r(0x100 + PX_CI), 0);
    assert_eq!(d.prdbc(), 512);
    let id = d.read(BUF, 512);
    assert_eq!(u16::from_le_bytes([id[0], id[1]]), 0x85c0);
    // the PIO setup FIS carries the ending status; an interrupt came
    assert_eq!(d.read(FB + 0x20, 1)[0], 0x5f);
    assert_eq!(d.read(FB + 0x20 + 15, 1)[0], STATUS_READY);
    assert_eq!(d.r(0x100 + PX_IS) & (IS_DHRS | IS_PSS), IS_DHRS | IS_PSS);
    assert_eq!(d.irq.0.last(), Some(&(0xfee0_0000, 0x41)));
    // INQUIRY: a removable CD/DVD drive
    d.issue(0xa0, Some(&[0x12, 0, 0, 0, 36, 0]), 36);
    let inq = d.read(BUF, 36);
    assert_eq!((inq[0], inq[1]), (0x05, 0x80));
    assert_eq!(&inq[8..16], b"TIDEMARK");
}

#[test]
fn reads_go_through_the_files_thread() {
    let image: Vec<u8> = (0..(4u32 << 20))
        .map(|k| (k / 2048) as u8 ^ (k as u8))
        .collect();
    let mut d = Driver::new(&[Some(image.len() as u64)]);
    // READ CAPACITY: 2048 blocks of 2 KiB
    d.issue(0xa0, Some(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]), 8);
    assert_eq!(d.read(BUF, 8), [0, 0, 0x07, 0xff, 0, 0, 0x08, 0]);
    // READ (10) of blocks 16 and 17 (the ISO 9660 volume descriptors)
    d.issue(0xa0, Some(&[0x28, 0, 0, 0, 0, 16, 0, 0, 2, 0]), 4096);
    assert_eq!(d.r(0x100 + PX_CI), 1, "in flight");
    let reads = d.hba.take_reads();
    assert_eq!((reads.len(), reads[0].lba, reads[0].blocks), (1, 16, 2));
    let (done, err) = execute_read(&reads[0], &d.mem, &mut ReadOnlyDisk(image.clone()));
    assert!(err.is_none());
    let Driver { hba, mem, irq } = &mut d;
    hba.complete(mem, &[done], irq);
    assert_eq!(d.r(0x100 + PX_CI), 0);
    assert_eq!(d.prdbc(), 4096);
    assert_eq!(d.read(BUF, 4096), image[16 * 2048..18 * 2048]);
    // past the end: an error, and the sense says why
    d.issue(0xa0, Some(&[0x28, 0, 0, 0, 0x08, 0, 0, 0, 1, 0]), 2048);
    assert_ne!(d.r(0x100 + PX_IS) & IS_TFES, 0);
    assert_eq!(
        d.r(0x100 + PX_TFD) & 0xff,
        (STATUS_READY | STATUS_ERR) as u32
    );
    d.w(0x100 + PX_IS, 0xffff_ffff);
    d.issue(0xa0, Some(&[0x03, 0, 0, 0, 18, 0]), 18);
    let sense = d.read(BUF, 18);
    assert_eq!((sense[2], sense[12]), (5, 0x21));
}

#[test]
fn an_ejected_drive_is_empty() {
    let mut d = Driver::new(&[Some(1 << 20)]);
    d.issue(0xa0, Some(&[0x00, 0, 0, 0, 0, 0]), 2);
    assert_eq!(d.r(0x100 + PX_IS) & IS_TFES, 0, "ready");
    d.issue(0xa0, Some(&[0x1b, 0, 0, 0, 0x02, 0]), 2);
    d.issue(0xa0, Some(&[0x00, 0, 0, 0, 0, 0]), 2);
    assert_ne!(d.r(0x100 + PX_IS) & IS_TFES, 0, "no medium");
    d.w(0x100 + PX_IS, 0xffff_ffff);
    d.issue(0xa0, Some(&[0x4a, 1, 0, 0, 0x10, 0, 0, 0, 8, 0]), 8);
    assert_eq!(
        d.read(BUF, 8),
        [0, 6, 4, 0x10, 3, 0, 0, 0],
        "a removal event, no medium"
    );
}
