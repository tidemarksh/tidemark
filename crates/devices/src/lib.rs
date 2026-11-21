//! Devices of the machine. A device reaches guest RAM only through `PhysMem` (so that an engine hears of its
//! writes), raises interrupts through [`Msi`], and reaches the outside world through the small traits here.

pub mod rtc;
pub mod uart;
pub mod virtio;

/// Where a device sends a message-signalled interrupt.
pub trait Msi {
    fn msi(&mut self, addr: u32, data: u32);
}

/// The backing store of a block device.
pub trait Disk: Send {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> bool;
    fn write(&mut self, offset: u64, data: &[u8]) -> bool;
    fn flush(&mut self) {}
}

/// Where an [`Overlay`] keeps the blocks that were written: numbered from 0, 4096 bytes each.
pub trait Blocks: Send {
    /// false: there is no room for block `k`
    fn put(&mut self, k: u32, data: &[u8; 4096]) -> bool;
    fn get(&mut self, k: u32, out: &mut [u8; 4096]);
}

/// Blocks in this program's own memory.
#[derive(Default)]
pub struct MemBlocks(Vec<Box<[u8; 4096]>>);

impl Blocks for MemBlocks {
    fn put(&mut self, k: u32, data: &[u8; 4096]) -> bool {
        if k as usize == self.0.len() {
            self.0.push(Box::new(*data));
        } else {
            *self.0[k as usize] = *data;
        }
        true
    }
    fn get(&mut self, k: u32, out: &mut [u8; 4096]) {
        *out = *self.0[k as usize];
    }
}

/// A disk whose writes are kept aside: the backing store is only read.
pub struct Overlay<D: Disk> {
    pub base: D,
    /// by block of the disk: its number among the written blocks
    written: std::collections::HashMap<u64, u32>,
    blocks: Box<dyn Blocks>,
}

impl<D: Disk> Overlay<D> {
    pub fn new(base: D) -> Overlay<D> {
        Self::with_blocks(base, Box::new(MemBlocks::default()))
    }
    /// The written blocks are kept in `blocks` (a VM whose own memory is small keeps them outside it).
    pub fn with_blocks(base: D, blocks: Box<dyn Blocks>) -> Overlay<D> {
        Overlay {
            base,
            written: Default::default(),
            blocks,
        }
    }
}

impl<D: Disk> Disk for Overlay<D> {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        let mut done = 0usize;
        let mut b = [0u8; 4096];
        while done < buf.len() {
            let at = offset + done as u64;
            let (blk, o) = (at / 4096, (at % 4096) as usize);
            let n = (4096 - o).min(buf.len() - done);
            match self.written.get(&blk) {
                Some(&k) => {
                    self.blocks.get(k, &mut b);
                    buf[done..done + n].copy_from_slice(&b[o..o + n]);
                }
                None => {
                    if !self.base.read(at, &mut buf[done..done + n]) {
                        return false;
                    }
                }
            }
            done += n;
        }
        true
    }
    fn write(&mut self, offset: u64, data: &[u8]) -> bool {
        let mut done = 0usize;
        let mut b = [0u8; 4096];
        while done < data.len() {
            let at = offset + done as u64;
            let (blk, o) = (at / 4096, (at % 4096) as usize);
            let n = (4096 - o).min(data.len() - done);
            let k = match self.written.get(&blk) {
                Some(&k) => {
                    if n < 4096 {
                        self.blocks.get(k, &mut b);
                    }
                    k
                }
                None => {
                    if n < 4096 && !self.base.read(blk * 4096, &mut b[..]) {
                        return false;
                    }
                    self.written.len() as u32
                }
            };
            b[o..o + n].copy_from_slice(&data[done..done + n]);
            if !self.blocks.put(k, &b) {
                return false;
            }
            self.written.insert(blk, k);
            done += n;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ramp;
    impl Disk for Ramp {
        fn read(&mut self, offset: u64, buf: &mut [u8]) -> bool {
            for (k, b) in buf.iter_mut().enumerate() {
                *b = (offset + k as u64) as u8;
            }
            true
        }
        fn write(&mut self, _offset: u64, _data: &[u8]) -> bool {
            panic!("the base of an overlay is never written")
        }
    }

    #[test]
    fn overlay_keeps_writes_and_reads_through_elsewhere() {
        let mut d = Overlay::new(Ramp);
        assert!(d.write(4090, &[0xaa; 12])); // crosses a block boundary
        let mut b = [0u8; 20];
        assert!(d.read(4086, &mut b));
        let mut want = [0u8; 20];
        for (k, w) in want.iter_mut().enumerate() {
            *w = if (4..16).contains(&k) {
                0xaa
            } else {
                (4086 + k) as u8
            };
        }
        assert_eq!(b, want);
        // a whole-block write does not read the base
        assert!(d.write(8192, &[1u8; 4096]));
        assert!(d.read(8192 + 4095, &mut b[..2]));
        assert_eq!(&b[..2], &[1, (8192u64 + 4096) as u8]);
    }
}
