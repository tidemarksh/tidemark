//! A CD/DVD drive's command set (SCSI MultiMedia Commands, MMC-6, and the SCSI primary commands a drive answers):
//! what the AHCI controller's ATAPI drives and the virtio-scsi controller's CD/DVD drive both run. Commands that need
//! no image are answered at once; a read of the image is handed back ([`Outcome::Read`]) for the thread that holds
//! the machine's files.

/// A CD/DVD block.
pub const BLOCK: u64 = 2048;

/// A sense: key, additional code, qualifier (MMC-6).
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sense(pub u8, pub u8, pub u8);
pub const NO_SENSE: Sense = Sense(0, 0, 0);
pub const NO_MEDIUM: Sense = Sense(2, 0x3a, 0);
pub const INVALID_COMMAND: Sense = Sense(5, 0x20, 0);
pub const OUT_OF_RANGE: Sense = Sense(5, 0x21, 0);
pub const INVALID_FIELD: Sense = Sense(5, 0x24, 0);
pub const REMOVAL_PREVENTED: Sense = Sense(5, 0x53, 2);

/// A CD/DVD drive and its medium.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct CdDrive {
    /// the image's blocks; none: the drive is empty
    blocks: Option<u64>,
    sense: Sense,
    prevent: bool,
    /// a media event to report once (MMC GET EVENT STATUS NOTIFICATION): 3, the medium was removed
    event: u8,
}

/// A medium error (the image could not be read).
pub const MEDIUM_ERROR: Sense = Sense(3, 0x11, 0);

pub(crate) fn be16(b: &[u8], o: usize) -> u32 {
    u16::from_be_bytes([b[o], b[o + 1]]) as u32
}
pub(crate) fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

/// What a packet command asks for.
pub enum Outcome {
    /// data for the host (cut to what it allows)
    Data(Vec<u8>),
    /// done, no data
    Done,
    /// a read of the image
    Read {
        lba: u64,
        blocks: u32,
    },
    Error(Sense),
}

pub(crate) fn cut(mut d: Vec<u8>, len: usize) -> Vec<u8> {
    d.truncate(len);
    d
}

impl CdDrive {
    /// A drive with an image of `blocks` blocks (none: empty).
    pub fn new(blocks: Option<u64>) -> CdDrive {
        CdDrive {
            blocks,
            sense: NO_SENSE,
            prevent: false,
            event: 0,
        }
    }

    /// The image's blocks, if the drive holds one.
    pub fn blocks(&self) -> Option<u64> {
        self.blocks
    }

    /// The sense the next REQUEST SENSE reports (after a command failed).
    pub fn set_sense(&mut self, s: Sense) {
        self.sense = s;
    }

    pub fn clear_sense(&mut self) {
        self.sense = NO_SENSE;
    }

    /// The fixed-format sense data of the current sense (for a transport that returns it with the failed command).
    pub fn sense_data(&self) -> [u8; 18] {
        let mut d = [0u8; 18];
        d[0] = 0x70;
        d[2] = self.sense.0;
        d[7] = 10;
        d[12] = self.sense.1;
        d[13] = self.sense.2;
        d
    }

    /// Run a command (its CDB, zero-padded to 16 bytes).
    pub fn command(&mut self, cdb: &[u8; 16]) -> Outcome {
        let cd = self;
        let blocks = cd.blocks;
        let need_medium = |o: Outcome| {
            if blocks.is_some() {
                o
            } else {
                Outcome::Error(NO_MEDIUM)
            }
        };
        match cdb[0] {
            // TEST UNIT READY
            0x00 => need_medium(Outcome::Done),
            // REQUEST SENSE
            0x03 => {
                let s = std::mem::replace(&mut cd.sense, NO_SENSE);
                let mut d = vec![0u8; 18];
                d[0] = 0x70;
                d[2] = s.0;
                d[7] = 10;
                d[12] = s.1;
                d[13] = s.2;
                d.truncate(cdb[4] as usize);
                Outcome::Data(d)
            }
            // INQUIRY
            0x12 => {
                let len = be16(cdb, 3) as usize;
                if cdb[1] & 1 != 0 {
                    // vital product data: only the list of pages
                    return if cdb[2] == 0 {
                        Outcome::Data(cut(vec![5, 0, 0, 1, 0], len))
                    } else {
                        Outcome::Error(INVALID_FIELD)
                    };
                }
                let mut d = vec![0u8; 36];
                d[0] = 0x05; // CD/DVD
                d[1] = 0x80; // removable
                d[2] = 0x05;
                d[3] = 0x02;
                d[4] = 31;
                d[8..16].copy_from_slice(b"TIDEMARK");
                d[16..32].copy_from_slice(b"DVD-ROM         ");
                d[32..36].copy_from_slice(b"1.0 ");
                Outcome::Data(cut(d, len))
            }
            // MODE SENSE (6) and (10)
            0x1a | 0x5a => {
                let page = cdb[2] & 0x3f;
                let mut pages = Vec::new();
                if page == 0x01 || page == 0x3f {
                    pages.extend_from_slice(&[0x01, 0x06, 0x00, 0x05, 0, 0, 0, 0]);
                }
                if page == 0x2a || page == 0x3f {
                    // capabilities: reads CD-R, CD-RW and DVD-ROM; no writing; ejects; a tray; speeds
                    let lock = if cd.prevent { 0x02 } else { 0 };
                    pages.extend_from_slice(&[
                        0x2a,
                        0x14,
                        0x3b,
                        0x00,
                        0x71,
                        0x60,
                        0x29 | lock,
                        0x00,
                        0x02,
                        0xc2,
                        0x00,
                        0x02,
                        0x02,
                        0x00,
                        0x02,
                        0xc2,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                    ]);
                }
                if pages.is_empty() {
                    return Outcome::Error(INVALID_FIELD);
                }
                if cdb[0] == 0x1a {
                    let mut d = vec![(3 + pages.len()) as u8, 0, 0, 0];
                    d.extend(pages);
                    Outcome::Data(cut(d, cdb[4] as usize))
                } else {
                    let mut d = vec![0u8; 8];
                    d[0..2].copy_from_slice(&((6 + pages.len()) as u16).to_be_bytes());
                    d.extend(pages);
                    Outcome::Data(cut(d, be16(cdb, 7) as usize))
                }
            }
            // START STOP UNIT: eject (the drive stays empty until the machine stops), load (nothing to load)
            0x1b => {
                let (load_eject, start) = (cdb[4] & 2 != 0, cdb[4] & 1 != 0);
                if load_eject && !start {
                    if cd.prevent {
                        return Outcome::Error(REMOVAL_PREVENTED);
                    }
                    if cd.blocks.take().is_some() {
                        cd.event = 3;
                    }
                }
                Outcome::Done
            }
            // PREVENT ALLOW MEDIUM REMOVAL
            0x1e => {
                cd.prevent = cdb[4] & 1 != 0;
                Outcome::Done
            }
            // READ CAPACITY
            0x25 => need_medium(match blocks {
                Some(b) => {
                    let mut d = (b.saturating_sub(1) as u32).to_be_bytes().to_vec();
                    d.extend_from_slice(&(BLOCK as u32).to_be_bytes());
                    Outcome::Data(d)
                }
                None => Outcome::Done,
            }),
            // READ (10), READ (12)
            0x28 | 0xa8 => {
                let lba = be32(cdb, 2) as u64;
                let count = if cdb[0] == 0x28 {
                    be16(cdb, 7)
                } else {
                    be32(cdb, 6)
                };
                match blocks {
                    None => Outcome::Error(NO_MEDIUM),
                    Some(b) if lba + count as u64 > b => Outcome::Error(OUT_OF_RANGE),
                    Some(_) if count == 0 => Outcome::Done,
                    Some(_) => Outcome::Read { lba, blocks: count },
                }
            }
            // READ TOC/PMA/ATIP: the table of contents (one data track) or the session
            0x43 => {
                let Some(b) = blocks else {
                    return Outcome::Error(NO_MEDIUM);
                };
                let msf = cdb[1] & 2 != 0;
                let format = match cdb[2] & 0x0f {
                    0 if cdb[9] >> 6 != 0 => cdb[9] >> 6,
                    f => f,
                };
                let addr = |lba: u64| -> [u8; 4] {
                    if msf {
                        let f = lba + 150;
                        [
                            0,
                            (f / (60 * 75)) as u8,
                            ((f / 75) % 60) as u8,
                            (f % 75) as u8,
                        ]
                    } else {
                        (lba as u32).to_be_bytes()
                    }
                };
                let mut d = vec![0, 0, 1, 1];
                match format {
                    0 => {
                        if cdb[6] <= 1 {
                            d.extend_from_slice(&[0, 0x14, 1, 0]);
                            d.extend_from_slice(&addr(0));
                        } else if cdb[6] != 0xaa {
                            return Outcome::Error(INVALID_FIELD);
                        }
                        d.extend_from_slice(&[0, 0x14, 0xaa, 0]);
                        d.extend_from_slice(&addr(b));
                    }
                    1 => {
                        d.extend_from_slice(&[0, 0x14, 1, 0]);
                        d.extend_from_slice(&addr(0));
                    }
                    _ => return Outcome::Error(INVALID_FIELD),
                }
                let n = (d.len() - 2) as u16;
                d[0..2].copy_from_slice(&n.to_be_bytes());
                Outcome::Data(cut(d, be16(cdb, 7) as usize))
            }
            // GET CONFIGURATION: the profiles (DVD-ROM, CD-ROM), the core feature, the removable medium
            0x46 => {
                let current: u16 = match blocks {
                    None => 0,
                    Some(b) if b * BLOCK > 900 << 20 => 0x0010,
                    Some(_) => 0x0008,
                };
                let features: Vec<(u16, Vec<u8>)> = vec![
                    (0x0000, {
                        let mut f = vec![0x00, 0x00, 0x03, 0x08];
                        for profile in [0x0010u16, 0x0008] {
                            f.extend_from_slice(&profile.to_be_bytes());
                            f.extend_from_slice(&[(profile == current) as u8, 0]);
                        }
                        f
                    }),
                    (0x0001, vec![0x00, 0x01, 0x0b, 0x08, 0, 0, 0, 2, 0, 0, 0, 0]),
                    (
                        0x0003,
                        vec![
                            0x00,
                            0x03,
                            // (persistent; current while a medium is in)
                            0x02 | (current != 0) as u8,
                            0x04,
                            0x29,
                            0,
                            0,
                            0,
                        ],
                    ),
                ];
                let rt = cdb[1] & 3;
                let start = be16(cdb, 2) as u16;
                let mut d = vec![0u8; 8];
                d[6..8].copy_from_slice(&current.to_be_bytes());
                for (code, f) in features {
                    if (rt == 2 && code == start) || (rt != 2 && code >= start) {
                        d.extend(f);
                    }
                }
                let n = (d.len() - 4) as u32;
                d[0..4].copy_from_slice(&n.to_be_bytes());
                Outcome::Data(cut(d, be16(cdb, 7) as usize))
            }
            // GET EVENT STATUS NOTIFICATION (polled): the media class
            0x4a => {
                if cdb[1] & 1 == 0 {
                    return Outcome::Error(INVALID_FIELD);
                }
                let len = be16(cdb, 7) as usize;
                if cdb[4] & 0x10 == 0 {
                    return Outcome::Data(cut(vec![0, 2, 0x80, 0x10], len));
                }
                let event = std::mem::take(&mut cd.event);
                let present = (blocks.is_some() as u8) << 1;
                Outcome::Data(cut(vec![0, 6, 0x04, 0x10, event, present, 0, 0], len))
            }
            // SET CD SPEED, MODE SELECT, ...: nothing to do
            0xbb | 0x55 | 0x15 => Outcome::Done,
            _ => Outcome::Error(INVALID_COMMAND),
        }
    }
}
