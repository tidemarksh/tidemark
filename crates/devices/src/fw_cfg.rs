//! The firmware configuration interface (fw_cfg): how the machine tells the firmware about itself (the memory map,
//! the number of processors, the ACPI tables, the boot order), as QEMU defines it (`docs/specs/fw_cfg.rst` in QEMU's
//! sources; written from the specification, not from QEMU's code).
//!
//! On a pc, ports: the selector at 0x510 (16 bits), the data at 0x511 (8 bits, sequential), and the DMA address at
//! 0x514 (64 bits, big-endian, written as two 32-bit halves; the write of the low half starts the transfer). On the
//! AArch64 virt machine, the same registers in memory ([`mmio_read`] and [`mmio_write`]): data at 0 (up to 8 bytes at
//! once), the selector at 8 (16 bits, big-endian), the DMA address at 16 (64 bits, big-endian).
//!
//! Items are numbered; files are items named in the file directory (item 0x19). A file may be dynamic
//! (`Content::Dynamic`): the machine makes it again whenever the firmware selects it, from its state at that moment
//! (the ACPI tables describe the PCI Express window the firmware has placed by then), and once when the directory
//! is read, for its size, which must not change.

use std::collections::BTreeMap;

pub const PORT_SELECTOR: u16 = 0x510;
pub const PORT_DATA: u16 = 0x511;
pub const PORT_DMA: u16 = 0x514;

pub const SIGNATURE: u16 = 0x00;
pub const ID: u16 = 0x01;
pub const RAM_SIZE: u16 = 0x03;
pub const NB_CPUS: u16 = 0x05;
pub const MAX_CPUS: u16 = 0x0f;
pub const FILE_DIR: u16 = 0x19;
/// The first item number given to files.
const FILE_FIRST: u16 = 0x20;

const DMA_ERROR: u32 = 1 << 0;
const DMA_READ: u32 = 1 << 1;
const DMA_SKIP: u32 = 1 << 2;
const DMA_SELECT: u32 = 1 << 3;
const DMA_WRITE: u32 = 1 << 4;

/// What a file holds.
pub enum Content {
    Bytes(Vec<u8>),
    /// made by the machine when it is used (`FwCfg::to_make`, `FwCfg::make`)
    Dynamic,
}

/// What a DMA transfer needs from the machine: guest memory.
pub trait DmaMem {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool;
    fn write(&mut self, addr: u64, data: &[u8]) -> bool;
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct FwCfg {
    #[serde(skip)]
    items: BTreeMap<u16, Vec<u8>>,
    #[serde(skip)]
    files: Vec<(String, u16)>,
    /// the dynamic files' items
    #[serde(skip)]
    dynamic: BTreeMap<u16, String>,
    selected: u16,
    offset: usize,
    dma_high: u32,
}

impl Default for FwCfg {
    fn default() -> Self {
        Self::new()
    }
}

impl FwCfg {
    /// Take a saved state (Suspend): where the guest was reading; the items are this machine's (made from its
    /// configuration, as they were when it was saved).
    pub fn restore(&mut self, mut saved: FwCfg) {
        saved.items = std::mem::take(&mut self.items);
        saved.files = std::mem::take(&mut self.files);
        saved.dynamic = std::mem::take(&mut self.dynamic);
        *self = saved;
    }

    pub fn new() -> FwCfg {
        let mut f = FwCfg {
            items: BTreeMap::new(),
            files: Vec::new(),
            dynamic: BTreeMap::new(),
            selected: 0,
            offset: 0,
            dma_high: 0,
        };
        f.items.insert(SIGNATURE, b"QEMU".to_vec());
        // bit 0: the traditional interface; bit 1: DMA
        f.items.insert(ID, 3u32.to_le_bytes().to_vec());
        f
    }

    pub fn set(&mut self, item: u16, content: Vec<u8>) {
        self.items.insert(item, content);
    }

    /// Add (or replace) a file.
    pub fn file(&mut self, name: &str, content: Content) {
        let item = match self.files.iter().find(|(n, _)| n == name) {
            Some(&(_, item)) => item,
            None => {
                let item = FILE_FIRST + self.files.len() as u16;
                self.files.push((name.to_string(), item));
                item
            }
        };
        match content {
            Content::Bytes(b) => {
                self.items.insert(item, b);
            }
            Content::Dynamic => {
                self.dynamic.insert(item, name.to_string());
                self.items.entry(item).or_default();
            }
        }
        self.items.insert(FILE_DIR, self.directory());
    }

    /// The contents of a file, as last made.
    pub fn has_file(&self, name: &str) -> bool {
        self.files.iter().any(|(n, _)| n == name)
    }

    pub fn file_bytes(&self, name: &str) -> Option<&[u8]> {
        let item = self.files.iter().find(|(n, _)| n == name)?.1;
        self.items.get(&item).map(|b| b.as_slice())
    }

    fn directory(&self) -> Vec<u8> {
        let mut d = (self.files.len() as u32).to_be_bytes().to_vec();
        let mut sorted: Vec<&(String, u16)> = self.files.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, item) in sorted {
            // (dynamic files are made before the directory is read: see `to_make`)
            let size = self.items.get(item).map_or(0, |b| b.len() as u32);
            d.extend_from_slice(&size.to_be_bytes());
            d.extend_from_slice(&item.to_be_bytes());
            d.extend_from_slice(&0u16.to_be_bytes());
            let mut n = [0u8; 56];
            n[..name.len().min(55)].copy_from_slice(&name.as_bytes()[..name.len().min(55)]);
            d.extend_from_slice(&n);
        }
        d
    }

    /// The dynamic files the machine must make before item `item` is used: all of them when it is the directory
    /// (their sizes are in it), or the item itself.
    pub fn to_make(&self, item: u16) -> Vec<String> {
        if item == FILE_DIR {
            return self.dynamic.values().cloned().collect();
        }
        self.dynamic.get(&item).cloned().into_iter().collect()
    }

    /// Give a dynamic file its contents (of the same size every time).
    pub fn make(&mut self, name: &str, content: Vec<u8>) {
        let Some(&(_, item)) = self.files.iter().find(|(n, _)| n == name) else {
            return;
        };
        let resized = self
            .items
            .get(&item)
            .is_some_and(|b| b.len() != content.len());
        self.items.insert(item, content);
        if resized {
            self.items.insert(FILE_DIR, self.directory());
        }
    }

    fn data(&self) -> &[u8] {
        self.items.get(&self.selected).map_or(&[], |b| b.as_slice())
    }

    pub fn select(&mut self, item: u16) {
        self.selected = item;
        self.offset = 0;
    }

    pub fn selected(&self) -> u16 {
        self.selected
    }

    pub fn read_data(&mut self) -> u8 {
        let v = self.data().get(self.offset).copied().unwrap_or(0);
        self.offset += 1;
        v
    }

    /// A write to the DMA address port: `high` is the port (0x514 the high half, 0x518 the low half), `v` the
    /// 32-bit value as the guest wrote it (big-endian on the wire). Returns the address of a transfer to run.
    pub fn dma_port(&mut self, low_half: bool, v: u32) -> Option<u64> {
        let v = u32::from_be(v);
        if low_half {
            let addr = ((self.dma_high as u64) << 32) | v as u64;
            self.dma_high = 0;
            Some(addr)
        } else {
            self.dma_high = v;
            None
        }
    }

    /// A read of the memory-mapped registers at `off`: the data (0..8, `size` bytes of the item in order), the
    /// selector (8, big-endian).
    pub fn mmio_read(&mut self, off: u64, size: u32) -> u64 {
        match off {
            0..=7 => {
                let mut v = 0u64;
                for k in 0..size.min(8) {
                    v |= (self.read_data() as u64) << (8 * k);
                }
                v
            }
            8 if size == 2 => self.selected.swap_bytes() as u64,
            _ => 0,
        }
    }

    /// A write of the memory-mapped registers at `off`: the selector (8, 16 bits big-endian), the DMA address
    /// (16, 64 bits big-endian, or two 32-bit halves of which the low one at 20 starts the transfer). Returns the
    /// address of a transfer to run. A selected item that is made dynamically is not made here: the AArch64 machine
    /// has none.
    pub fn mmio_write(&mut self, off: u64, size: u32, v: u64) -> Option<u64> {
        match (off, size) {
            (8, 2) => {
                self.select(u16::from_be(v as u16));
                None
            }
            (16, 8) => {
                self.dma_high = 0;
                Some(u64::from_be(v))
            }
            (16, 4) => self.dma_port(false, v as u32),
            (20, 4) => self.dma_port(true, v as u32),
            _ => None,
        }
    }

    /// Run the DMA transfer described at `addr` in guest memory. `make` makes dynamic files on the way.
    pub fn dma(&mut self, addr: u64, mem: &mut dyn DmaMem, make: &mut dyn FnMut(&mut FwCfg, &str)) {
        let mut desc = [0u8; 16];
        if !mem.read(addr, &mut desc) {
            return;
        }
        let control = u32::from_be_bytes(desc[0..4].try_into().unwrap());
        let length = u32::from_be_bytes(desc[4..8].try_into().unwrap()) as usize;
        let address = u64::from_be_bytes(desc[8..16].try_into().unwrap());
        if control & DMA_SELECT != 0 {
            let item = (control >> 16) as u16;
            for name in self.to_make(item) {
                make(self, &name);
            }
            self.select(item);
        }
        let mut status = 0u32;
        if control & DMA_READ != 0 {
            let data = self.data();
            let mut buf = vec![0u8; length];
            let start = self.offset.min(data.len());
            let n = (data.len() - start).min(length);
            buf[..n].copy_from_slice(&data[start..start + n]);
            if !mem.write(address, &buf) {
                status |= DMA_ERROR;
            }
            self.offset += length;
        } else if control & DMA_SKIP != 0 {
            self.offset += length;
        } else if control & DMA_WRITE != 0 {
            // (no item is writable: the write is refused)
            status |= DMA_ERROR;
        }
        // the transfer is complete: the control field becomes 0, or has the error bit
        let _ = mem.write(addr, &status.to_be_bytes());
    }
}

/// The commands of the ACPI table loader (the file `etc/table-loader`): what the firmware does with the files that
/// hold the tables.
pub mod loader {
    pub const ZONE_HIGH: u8 = 1;
    pub const ZONE_FSEG: u8 = 2;

    fn name(out: &mut Vec<u8>, n: &str) {
        let mut b = [0u8; 56];
        b[..n.len()].copy_from_slice(n.as_bytes());
        out.extend_from_slice(&b);
    }
    fn pad(out: &mut Vec<u8>, start: usize) {
        out.resize(start + 128, 0);
    }

    /// Allocate memory for `file` and copy it there.
    pub fn allocate(out: &mut Vec<u8>, file: &str, align: u32, zone: u8) {
        let s = out.len();
        out.extend_from_slice(&1u32.to_le_bytes());
        name(out, file);
        out.extend_from_slice(&align.to_le_bytes());
        out.push(zone);
        pad(out, s);
    }

    /// Add the address `src` was placed at to the `size`-byte little-endian value at `offset` in `dest`.
    pub fn add_pointer(out: &mut Vec<u8>, dest: &str, src: &str, offset: u32, size: u8) {
        let s = out.len();
        out.extend_from_slice(&2u32.to_le_bytes());
        name(out, dest);
        name(out, src);
        out.extend_from_slice(&offset.to_le_bytes());
        out.push(size);
        pad(out, s);
    }

    /// Set the byte at `result` in `file` so that `start..start + length` sums to zero.
    pub fn add_checksum(out: &mut Vec<u8>, file: &str, result: u32, start: u32, length: u32) {
        let s = out.len();
        out.extend_from_slice(&3u32.to_le_bytes());
        name(out, file);
        out.extend_from_slice(&result.to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&length.to_le_bytes());
        pad(out, s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl DmaMem for Mem {
        fn read(&mut self, a: u64, out: &mut [u8]) -> bool {
            out.copy_from_slice(&self.0[a as usize..a as usize + out.len()]);
            true
        }
        fn write(&mut self, a: u64, d: &[u8]) -> bool {
            self.0[a as usize..a as usize + d.len()].copy_from_slice(d);
            true
        }
    }

    #[test]
    fn signature_directory_and_dma() {
        let mut f = FwCfg::new();
        f.file("etc/e820", Content::Bytes(vec![1, 2, 3, 4]));
        f.file("etc/acpi/tables", Content::Dynamic);
        f.select(SIGNATURE);
        let sig: Vec<u8> = (0..4).map(|_| f.read_data()).collect();
        assert_eq!(&sig, b"QEMU");
        // DMA: select the directory (which makes the lazy file) and read it
        let mut m = Mem(vec![0; 4096]);
        let ctl = ((FILE_DIR as u32) << 16) | DMA_SELECT | DMA_READ;
        m.0[0..4].copy_from_slice(&ctl.to_be_bytes());
        m.0[4..8].copy_from_slice(&(4u32 + 2 * 64).to_be_bytes());
        m.0[8..16].copy_from_slice(&0x100u64.to_be_bytes());
        let mut made = Vec::new();
        f.dma(0, &mut m, &mut |f, name| {
            made.push(name.to_string());
            f.make(name, vec![9; 40]);
        });
        assert_eq!(made, vec!["etc/acpi/tables".to_string()]);
        assert_eq!(&m.0[0..4], &[0, 0, 0, 0], "done without error");
        assert_eq!(u32::from_be_bytes(m.0[0x100..0x104].try_into().unwrap()), 2);
        // the entries are sorted by name: etc/acpi/tables (40 bytes), then etc/e820 (4)
        let e = &m.0[0x104..];
        assert_eq!(u32::from_be_bytes(e[0..4].try_into().unwrap()), 40);
        assert_eq!(&e[8..23], b"etc/acpi/tables");
        assert_eq!(u32::from_be_bytes(e[64..68].try_into().unwrap()), 4);
        assert_eq!(f.file_bytes("etc/acpi/tables").map(|b| b.len()), Some(40));
    }

    /// The memory-mapped registers as EDK2's ArmVirtPkg and Linux use them: a big-endian selector, an 8-byte data
    /// read, a DMA address as one 64-bit big-endian write or as two halves.
    #[test]
    fn memory_mapped_registers() {
        let mut f = FwCfg::new();
        f.file("bootorder", Content::Bytes(b"/pci@i0cf8/x".to_vec()));
        assert_eq!(f.mmio_write(8, 2, (SIGNATURE).swap_bytes() as u64), None);
        assert_eq!(f.mmio_read(0, 4), u32::from_le_bytes(*b"QEMU") as u64);
        assert_eq!(f.mmio_read(8, 2), 0);
        f.mmio_write(8, 2, ID.swap_bytes() as u64);
        assert_eq!(f.mmio_read(0, 1), 3, "DMA offered");
        assert_eq!(f.mmio_write(16, 8, 0x1234u64.swap_bytes()), Some(0x1234));
        assert_eq!(f.mmio_write(16, 4, 0x1u32.swap_bytes() as u64), None);
        assert_eq!(
            f.mmio_write(20, 4, 0x80u32.swap_bytes() as u64),
            Some(0x1_0000_0080)
        );
    }
}
