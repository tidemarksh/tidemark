//! The flash that holds the UEFI variables (the variable store of OVMF and of ArmVirtQemu), with the Intel command
//! set of CFI flash (read array, program, buffered program, block erase, status), as EDK2 uses it: OVMF byte by byte
//! (`OvmfPkg/QemuFlashFvbServicesRuntimeDxe/QemuFlash.c`), ArmVirtQemu in 32-bit words on a bank of two 16-bit chips
//! side by side, each command written to both (`OvmfPkg/VirtNorFlashDxe`). A command is recognised by its low byte,
//! so both forms work. The firmware's code is not here: it is read-only memory mapped next to it.
//!
//! What is written is noted by block, for whoever keeps the store (the thread that holds the machine's files).

use std::collections::BTreeSet;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    ReadArray,
    ReadStatus,
    ReadId,
    /// the next write is the byte to program
    Program,
    /// the next write confirms the erase of the block at this offset
    EraseSetup(usize),
    /// buffered program: the next write is the number of writes to come, less one
    BufferCount,
    /// buffered program: this many data writes remain
    Buffer(usize),
    /// buffered program: the next write confirms it
    BufferConfirm,
    /// the next write locks, unlocks or locks down a block (blocks are never locked here)
    LockSetup,
}

const STATUS_READY: u8 = 0x80;
const STATUS_ERASE_ERROR: u8 = 0x20;
const STATUS_PROGRAM_ERROR: u8 = 0x10;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Flash {
    pub base: u64,
    #[serde(skip)]
    data: Vec<u8>,
    block: usize,
    mode: Mode,
    status: u8,
    #[serde(skip)]
    dirty: BTreeSet<usize>,
}

impl Flash {
    /// Take a saved state (Suspend): the command state; the store's contents are this machine's (read from its file,
    /// which was written when the machine stopped).
    pub fn restore(&mut self, mut saved: Flash) {
        saved.data = std::mem::take(&mut self.data);
        saved.dirty = std::mem::take(&mut self.dirty);
        *self = saved;
    }

    /// A flash at guest-physical `base` holding `data`, erased in blocks of `block` bytes.
    pub fn new(base: u64, data: Vec<u8>, block: usize) -> Flash {
        Flash {
            base,
            data,
            block,
            mode: Mode::ReadArray,
            status: STATUS_READY,
            dirty: BTreeSet::new(),
        }
    }

    pub fn contains(&self, pa: u64) -> bool {
        (self.base..self.base + self.data.len() as u64).contains(&pa)
    }

    pub fn read(&self, pa: u64, size: u32) -> u64 {
        let off = (pa - self.base) as usize;
        let mut v = 0u64;
        for k in 0..size as usize {
            let b = match self.mode {
                Mode::ReadArray => self.data.get(off + k).copied().unwrap_or(0xff),
                Mode::ReadStatus
                | Mode::Program
                | Mode::EraseSetup(_)
                | Mode::BufferCount
                | Mode::Buffer(_)
                | Mode::BufferConfirm
                | Mode::LockSetup => self.status,
                // as QEMU's: by word of the access's width, the manufacturer (Intel), the device, then the block's
                // lock state (0: unlocked), each chip of a 32-bit bank (two 16-bit chips) answering for itself
                Mode::ReadId => {
                    let index = (off / size as usize) & 0xff;
                    let id: u16 = match index {
                        0 => 0x89,
                        1 => 0x18,
                        _ => 0,
                    };
                    let word = if size == 4 {
                        id as u32 | (id as u32) << 16
                    } else {
                        id as u32
                    };
                    (word >> (8 * (k % 4))) as u8
                }
            };
            v |= (b as u64) << (8 * k);
        }
        v
    }

    pub fn write(&mut self, pa: u64, size: u32, v: u64) {
        let off = (pa - self.base) as usize;
        match self.mode {
            Mode::Program => {
                self.program(off, size, v);
                self.status = STATUS_READY;
                self.mode = Mode::ReadStatus;
            }
            // (the count is per chip: the low 16 bits)
            Mode::BufferCount => self.mode = Mode::Buffer((v & 0xffff) as usize + 1),
            Mode::Buffer(n) => {
                self.program(off, size, v);
                self.mode = if n > 1 {
                    Mode::Buffer(n - 1)
                } else {
                    Mode::BufferConfirm
                };
            }
            Mode::BufferConfirm => {
                if v as u8 != 0xd0 {
                    self.status |= STATUS_PROGRAM_ERROR;
                }
                self.status |= STATUS_READY;
                self.mode = Mode::ReadStatus;
            }
            // (QEMU's: done at once, the ready bit set again even after a Clear Status)
            Mode::LockSetup => {
                self.status |= STATUS_READY;
                self.mode = Mode::ReadStatus;
            }
            Mode::EraseSetup(at) => {
                if v as u8 == 0xd0 {
                    let start = at / self.block * self.block;
                    let end = (start + self.block).min(self.data.len());
                    self.data[start..end].fill(0xff);
                    self.dirty.insert(at / self.block);
                    self.status = STATUS_READY;
                } else {
                    self.status |= STATUS_ERASE_ERROR | STATUS_PROGRAM_ERROR;
                }
                self.mode = Mode::ReadStatus;
            }
            _ => match v as u8 {
                0xff | 0x00 => self.mode = Mode::ReadArray,
                0x10 | 0x40 => self.mode = Mode::Program,
                0x20 => self.mode = Mode::EraseSetup(off),
                // (the buffer is available at once: the ready bit says so, even after a Clear Status, as QEMU's)
                0xe8 => {
                    self.status |= STATUS_READY;
                    self.mode = Mode::BufferCount;
                }
                0x60 => self.mode = Mode::LockSetup,
                // clear status: the read mode stays; the ready bit too is clear until the next operation (as QEMU's,
                // which OVMF's detection relies on)
                0x50 => self.status = 0,
                0x70 => self.mode = Mode::ReadStatus,
                0x90 => self.mode = Mode::ReadId,
                _ => {}
            },
        }
    }

    fn program(&mut self, off: usize, size: u32, v: u64) {
        for k in 0..size as usize {
            if let Some(b) = self.data.get_mut(off + k) {
                *b = (v >> (8 * k)) as u8;
            }
        }
        self.dirty.insert(off / self.block);
        if (off + size as usize - 1) / self.block != off / self.block {
            self.dirty.insert((off + size as usize - 1) / self.block);
        }
    }

    /// The blocks written since this was last asked: (offset in the store, bytes).
    pub fn take_dirty(&mut self) -> Vec<(usize, Vec<u8>)> {
        std::mem::take(&mut self.dirty)
            .into_iter()
            .map(|b| {
                let start = b * self.block;
                (
                    start,
                    self.data[start..(start + self.block).min(self.data.len())].to_vec(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OVMF's detection: clear status, read status (0), program the byte it read, read status (ready, no error).
    #[test]
    fn detected_as_writable_flash_by_ovmf() {
        let mut f = Flash::new(0xffc0_0000, vec![0x5a; 0x2000], 0x1000);
        let p = 0xffc0_0000;
        let original = f.read(p, 1) as u8;
        f.write(p, 1, 0x50);
        let probe = f.read(p, 1) as u8;
        assert_eq!(probe, original, "still reads the array");
        f.write(p, 1, 0x70);
        assert_eq!(f.read(p, 1), 0x00, "cleared status");
        f.write(p, 1, 0x10);
        f.write(p, 1, original as u64);
        f.write(p, 1, 0x70);
        assert_eq!(f.read(p, 1) as u8 & 0x10, 0, "no programming error");
        f.write(p, 1, 0xff);
        assert_eq!(f.read(p, 1), 0x5a);
        // erase the second block, program a byte in it
        f.write(p + 0x1000, 1, 0x20);
        f.write(p + 0x1000, 1, 0xd0);
        f.write(p, 1, 0xff);
        assert_eq!(f.read(p + 0x1abc, 1), 0xff);
        f.write(p + 0x1abc, 1, 0x10);
        f.write(p + 0x1abc, 1, 0x42);
        f.write(p, 1, 0xff);
        assert_eq!(f.read(p + 0x1abc, 2), 0xff42);
        let dirty = f.take_dirty();
        assert_eq!(
            dirty.iter().map(|d| d.0).collect::<Vec<_>>(),
            vec![0, 0x1000]
        );
        assert!(f.take_dirty().is_empty());
    }

    /// ArmVirtQemu's VirtNorFlashDxe after an earlier Clear Status: a block's lock state (Read ID, the block's third
    /// word) is "unlocked", and an unlock still ends with the ready bit (the firmware waits for it).
    #[test]
    fn lock_state_and_unlock_after_clear_status() {
        let dual = |c: u64| c | c << 16;
        let mut f = Flash::new(0x0400_0000, vec![0xff; 0x8_0000], 0x4_0000);
        let block = 0x0400_0000 + 0x4_0000;
        f.write(block, 4, dual(0x50));
        f.write(block + 8, 4, dual(0x90));
        assert_eq!(f.read(block, 4), 0x0089_0089, "manufacturer");
        assert_eq!(f.read(block + 4, 4), 0x0018_0018, "device");
        assert_eq!(f.read(block + 8, 4), 0, "not locked");
        f.write(block, 4, dual(0x60));
        f.write(block, 4, dual(0xd0));
        f.write(block, 4, dual(0x70));
        assert_eq!(f.read(block, 4) & dual(0x80), dual(0x80), "ready");
        // a buffered program after another Clear Status: the buffer is said available
        f.write(block, 4, dual(0x50));
        f.write(block, 4, dual(0xe8));
        assert_eq!(
            f.read(block, 4) & dual(0x80),
            dual(0x80),
            "buffer available"
        );
    }

    /// ArmVirtQemu's VirtNorFlashDxe: 32-bit commands to two chips at once, a buffered program of three words.
    #[test]
    fn buffered_program_on_a_bank_of_two_chips() {
        let dual = |c: u64| c | c << 16;
        let mut f = Flash::new(0x0400_0000, vec![0xff; 0x8_0000], 0x4_0000);
        let p = 0x0400_0000 + 0x4_0000 + 0x100;
        f.write(p, 4, dual(0xe8));
        assert_eq!(
            f.read(p, 4) & dual(0x80),
            dual(0x80),
            "ready for the buffer"
        );
        f.write(p, 4, dual(2));
        for (k, w) in [0x1111_2222u64, 0x3333_4444, 0x5555_6666]
            .into_iter()
            .enumerate()
        {
            f.write(p + 4 * k as u64, 4, w);
        }
        f.write(p, 4, dual(0xd0));
        assert_eq!(f.read(p, 4) & dual(0xb0), dual(0x80), "ready, no error");
        f.write(p, 4, dual(0xff));
        assert_eq!(f.read(p + 4, 4), 0x3333_4444);
        assert_eq!(f.read(p + 12, 4), 0xffff_ffff);
        assert_eq!(
            f.take_dirty().iter().map(|d| d.0).collect::<Vec<_>>(),
            vec![0x4_0000]
        );
    }
}
