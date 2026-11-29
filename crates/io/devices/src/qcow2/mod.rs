//! Disk images in the qcow2 format, version 3, as QEMU defines it (`docs/interop/qcow2.rst` in QEMU's sources).
//!
//! A qcow2 file holds a virtual disk of a fixed size and takes room only for the clusters that were written: a
//! two-level table (L1, L2) maps each cluster of the virtual disk to a cluster of the file, and a two-level table of
//! reference counts (the refcount table and its blocks) says which clusters of the file are in use.
//!
//! What this implementation does and does not do:
//!
//! - It reads and writes the active image: data clusters, clusters that read as zeros, discards that give clusters
//!   back. Freed clusters are used again, and the file is shortened when its end is free.
//! - An image may be over another (its backing file, named in its header): it holds only the clusters written to it,
//!   and reads the rest from the image below, which its user opens and gives it ([`Qcow2::set_backing`]). The image
//!   below is never written: a cluster's first write takes the rest of the cluster from it, and a cluster discarded or
//!   zeroed is marked as reading zeros (rather than given back, which would show the image below again).
//! - It refuses, rather than guesses, what it does not implement: internal snapshots, compressed and
//!   encrypted clusters, external data files, extended L2 entries, reference counts other than 16 bits, version 2.
//!   Images made elsewhere are read by [`Source`] (which takes versions 2 and 3 and compressed clusters) and written
//!   anew in this form when they are imported.
//! - Metadata is cached in memory and written by [`Qcow2::flush`] (and when a table must leave the cache), in an
//!   order that keeps the file consistent if writing stops at any point: reference counts are durable before a
//!   table points at the clusters they count, a new L2 table is durable before the L1 table points at it, and a
//!   cluster is counted free only once no durable table points at it. Stopping between flushes can leave clusters
//!   counted but unused (a leak: wasted room, never wrong data), which [`Qcow2::check`] reports.
//! - Data written by [`Qcow2::write`] goes to the file at once; like a disk with a write cache, it is durable after
//!   the next [`Qcow2::flush`].
//! - The file grows only by being written to: every cluster is written whole the first time, and the file's size is
//!   only ever made smaller. (Chromium 155 crashes, the whole browser, when a file of its storage is made larger
//!   with `truncate` again and again: at about 1 GiB in steps of 1 MiB. Writes past the end do not.)

use std::collections::HashMap;
use std::fmt;
use std::io;

#[cfg(test)]
mod tests;

/// Where an image's bytes are: a file, as the browser's storage or the host's file system provides it.
pub trait Storage {
    fn size(&mut self) -> io::Result<u64>;
    /// Fill `buf` from `offset`; the whole range is inside the file.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Write `data` at `offset`; past the end, the file grows (with zeros in any gap).
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
    /// Shorten the file (this implementation never makes a file larger this way).
    fn set_size(&mut self, size: u64) -> io::Result<()>;
    /// Make everything written so far durable.
    fn flush(&mut self) -> io::Result<()>;
}

/// A file in memory.
#[derive(Default, Clone)]
pub struct MemStorage {
    pub data: Vec<u8>,
}

impl Storage for MemStorage {
    fn size(&mut self) -> io::Result<u64> {
        Ok(self.data.len() as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = offset as usize;
        let end = start
            .checked_add(buf.len())
            .filter(|&e| e <= self.data.len());
        let end =
            end.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end"))?;
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let end = offset as usize + data.len();
        if self.data.len() < end {
            self.data.resize(end, 0);
        }
        self.data[offset as usize..end].copy_from_slice(data);
        Ok(())
    }
    fn set_size(&mut self, size: u64) -> io::Result<()> {
        self.data.resize(size as usize, 0);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
impl Storage for std::fs::File {
    fn size(&mut self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.seek(SeekFrom::Start(offset))?;
        self.read_exact(buf)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        self.seek(SeekFrom::Start(offset))?;
        self.write_all(data)
    }
    fn set_size(&mut self, size: u64) -> io::Result<()> {
        self.set_len(size)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The image breaks a rule of the format.
    Corrupt(String),
    /// A valid image that uses something this implementation does not.
    Unsupported(String),
    /// A request reaches past the end of the virtual disk.
    OutOfRange,
    /// The image needs more room than its refcount table can count.
    Full,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Corrupt(what) => write!(f, "the image is corrupt: {what}"),
            Error::Unsupported(what) => write!(f, "the image uses something not supported: {what}"),
            Error::OutOfRange => write!(f, "the request reaches past the end of the disk"),
            Error::Full => write!(f, "the image has no room left in its refcount table"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        match e {
            Error::Io(e) => e,
            other => io::Error::other(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub mod source;
pub use source::Source;

const MAGIC: u32 = 0x5146_49fb;
const VERSION: u32 = 3;
const HEADER_LENGTH: u32 = 104;
/// Reference counts of 16 bits.
const REFCOUNT_ORDER: u32 = 4;
/// The cluster size of new images: 64 KiB.
pub const DEFAULT_CLUSTER_BITS: u32 = 16;
/// The largest virtual disk a new image may have.
pub const MAX_SIZE: u64 = 64 << 40;
/// The largest L1 table this implementation reads.
const MAX_L1_BYTES: u64 = 32 << 20;
/// The largest refcount table this implementation reads.
const MAX_REFCOUNT_TABLE_BYTES: u64 = 8 << 20;
/// How many bytes of L2 tables are kept in memory at most (a 64 KiB table maps 512 MiB of the virtual disk).
const L2_CACHE_BYTES: u64 = 32 << 20;

/// Bits 9 to 55 of L1 and L2 entries: the offset of a cluster in the file.
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
/// L1 and L2 entries: the cluster's reference count is exactly 1, so it may be written in place.
const COPIED: u64 = 1 << 63;
/// L2 entries: the cluster is compressed.
const COMPRESSED: u64 = 1 << 62;
/// L2 entries: the cluster reads as zeros.
const ZERO: u64 = 1;
/// Bits of an L1 entry that must be zero.
const L1_RESERVED: u64 = 0x7f00_0000_0000_01ff;
/// Bits of a standard L2 entry that must be zero.
const L2_RESERVED: u64 = 0x3f00_0000_0000_01fe;
/// Bits of a refcount table entry that must be zero.
const RT_RESERVED: u64 = 0x1ff;

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

/// A cached L2 table.
struct L2Table {
    entries: Vec<u64>,
    dirty: bool,
    /// when it was last used (for choosing which table leaves the cache)
    used: u64,
}

/// A cached refcount block.
struct RefBlock {
    counts: Vec<u16>,
    dirty: bool,
}

/// What an L2 entry says about its cluster of the virtual disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapping {
    /// No cluster: reads as the image below (zeros with none).
    Unallocated,
    /// Reads as zeros; `Some`: a cluster of the file is still kept for it.
    Zero(Option<u64>),
    /// The data is at this offset of the file.
    Data(u64),
}

/// What [`Qcow2::check`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Clusters counted as used that nothing refers to (room wasted, not wrong data).
    pub leaked_clusters: u64,
    /// Breaks of the format's rules.
    pub errors: Vec<String>,
}

pub struct Qcow2<S: Storage> {
    storage: S,
    cluster_bits: u32,
    cluster_size: u64,
    size: u64,
    /// entries per L2 table
    l2_entries: u64,
    /// counts per refcount block
    refblock_entries: u64,
    l1: Vec<u64>,
    l1_offset: u64,
    l1_dirty: bool,
    l2_cache: HashMap<u64, L2Table>,
    l2_cache_tables: usize,
    clock: u64,
    refcount_table: Vec<u64>,
    refcount_table_offset: u64,
    refcount_table_dirty: bool,
    refblocks: HashMap<u64, RefBlock>,
    /// where the file ends once every cluster allocated so far is written
    file_len: u64,
    /// the end of the clusters counted as used (no further than `file_len`)
    used_end: u64,
    /// no cluster below this one is free
    free_hint: u64,
    /// clusters no table points at any more, counted as used until the tables are durable (`flush`)
    pending_free: Vec<u64>,
    /// something was written to the storage since it was last flushed
    unflushed: bool,
    /// the name of the image this one is over, and that image once given
    backing_name: Option<String>,
    backing: Option<Box<dyn Backing>>,
}

/// The image an image is over (its backing file): read where the image holds nothing of its own.
pub trait Backing: Send {
    /// The size of its virtual disk (past it, the image over it reads zeros).
    fn size(&self) -> u64;
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()>;
}

impl<S: Storage + Send> Backing for Qcow2<S> {
    fn size(&self) -> u64 {
        Qcow2::size(self)
    }
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        Qcow2::read(self, offset, buf)
    }
}

/// Where a new image's header keeps the name of its backing file: after the header and the end of its (no)
/// extensions, as QEMU puts it.
const BACKING_NAME_AT: u64 = HEADER_LENGTH as u64 + 8;
/// The longest backing file name (as QEMU's).
const MAX_BACKING_NAME: usize = 1023;

/// The bytes start a qcow2 image (of any version).
pub fn is_qcow2(head: &[u8]) -> bool {
    head.len() >= 4 && be32(head, 0) == MAGIC
}

impl<S: Storage> Qcow2<S> {
    /// A new, empty image of `size` bytes (a multiple of 512) with 64 KiB clusters, written to `storage`.
    pub fn create(storage: S, size: u64) -> Result<Self> {
        Self::create_with(storage, size, DEFAULT_CLUSTER_BITS)
    }

    /// A new, empty image with clusters of `1 << cluster_bits` bytes.
    pub fn create_with(storage: S, size: u64, cluster_bits: u32) -> Result<Self> {
        Self::create_image(storage, size, cluster_bits, None)
    }

    /// A new image of `size` bytes over the image named `backing` (which [`set_backing`](Self::set_backing) gives):
    /// it holds nothing yet, and reads as that image.
    pub fn create_over(storage: S, size: u64, backing: &str) -> Result<Self> {
        Self::create_image(storage, size, DEFAULT_CLUSTER_BITS, Some(backing))
    }

    fn create_image(
        mut storage: S,
        size: u64,
        cluster_bits: u32,
        backing: Option<&str>,
    ) -> Result<Self> {
        if size == 0 || !size.is_multiple_of(512) || size > MAX_SIZE {
            return Err(Error::Unsupported(format!(
                "a disk of {size} bytes (it must be a positive multiple of 512)"
            )));
        }
        if !(9..=21).contains(&cluster_bits) {
            return Err(Error::Unsupported(format!(
                "clusters of 2^{cluster_bits} bytes"
            )));
        }
        let cs = 1u64 << cluster_bits;
        let l2_entries = cs / 8;
        let refblock_entries = cs * 8 / 16;
        let l1_size = size.div_ceil(cs * l2_entries);
        let l1_clusters = (l1_size * 8).div_ceil(cs);
        // Room the file can come to need: every data cluster, every L2 table, the fixed metadata, all twice over
        // (clusters freed by a discard are counted until the next flush, and their replacements meanwhile).
        let most_clusters = 2 * (size.div_ceil(cs) + l1_size + l1_clusters + 16);
        let refblocks = most_clusters.div_ceil(refblock_entries);
        let rt_clusters = (refblocks * 8).div_ceil(cs);
        // cluster 0: the header; then the refcount table, the first refcount block, the L1 table
        let rt_offset = cs;
        let refblock_offset = rt_offset + rt_clusters * cs;
        let l1_offset = refblock_offset + cs;
        let used = l1_offset / cs + l1_clusters;
        if used > refblock_entries {
            return Err(Error::Unsupported(format!(
                "a disk of {size} bytes with clusters of {cs} bytes"
            )));
        }

        let mut header = vec![0u8; cs as usize];
        header[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        header[4..8].copy_from_slice(&VERSION.to_be_bytes());
        header[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
        header[24..32].copy_from_slice(&size.to_be_bytes());
        header[36..40].copy_from_slice(&(l1_size as u32).to_be_bytes());
        header[40..48].copy_from_slice(&l1_offset.to_be_bytes());
        header[48..56].copy_from_slice(&rt_offset.to_be_bytes());
        header[56..60].copy_from_slice(&(rt_clusters as u32).to_be_bytes());
        header[96..100].copy_from_slice(&REFCOUNT_ORDER.to_be_bytes());
        header[100..104].copy_from_slice(&HEADER_LENGTH.to_be_bytes());
        // (the header extensions end at once: the bytes after the header are zero, the end-of-extensions marker)
        if let Some(name) = backing {
            let at = BACKING_NAME_AT as usize;
            if name.is_empty() || name.len() > MAX_BACKING_NAME || at + name.len() > cs as usize {
                return Err(Error::Unsupported(format!("a backing file named {name:?}")));
            }
            header[8..16].copy_from_slice(&BACKING_NAME_AT.to_be_bytes());
            header[16..20].copy_from_slice(&(name.len() as u32).to_be_bytes());
            header[at..at + name.len()].copy_from_slice(name.as_bytes());
        }

        let mut table = vec![0u8; (rt_clusters * cs) as usize];
        table[0..8].copy_from_slice(&refblock_offset.to_be_bytes());
        let mut block = vec![0u8; cs as usize];
        for c in 0..used as usize {
            block[2 * c..2 * c + 2].copy_from_slice(&1u16.to_be_bytes());
        }
        storage.set_size(0)?;
        storage.write_at(rt_offset, &table)?;
        storage.write_at(refblock_offset, &block)?;
        storage.write_at(l1_offset, &vec![0u8; (l1_clusters * cs) as usize])?;
        storage.flush()?;
        // the header last: a file without it is not an image
        storage.write_at(0, &header)?;
        storage.flush()?;
        Self::open(storage)
    }

    /// Open an image (for reading and writing).
    pub fn open(mut storage: S) -> Result<Self> {
        let file_len = storage.size()?;
        if file_len < HEADER_LENGTH as u64 {
            return Err(Error::Corrupt("the file is shorter than a header".into()));
        }
        let mut h = [0u8; HEADER_LENGTH as usize];
        storage.read_at(0, &mut h)?;
        if be32(&h, 0) != MAGIC {
            return Err(Error::Corrupt(
                "not a qcow2 image (wrong magic number)".into(),
            ));
        }
        match be32(&h, 4) {
            3 => {}
            2 => return Err(Error::Unsupported("version 2".into())),
            v => return Err(Error::Corrupt(format!("unknown version {v}"))),
        }
        let cluster_bits = be32(&h, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(Error::Corrupt(format!(
                "clusters of 2^{cluster_bits} bytes"
            )));
        }
        let cs = 1u64 << cluster_bits;
        let header_length = be32(&h, 100) as u64;
        if header_length < HEADER_LENGTH as u64
            || header_length > cs
            || !header_length.is_multiple_of(8)
        {
            return Err(Error::Corrupt(format!("a header of {header_length} bytes")));
        }
        let backing_name = match (be64(&h, 8), be32(&h, 16) as usize) {
            (0, _) => None,
            (at, len) => {
                if len == 0
                    || len > MAX_BACKING_NAME
                    || at
                        .checked_add(len as u64)
                        .is_none_or(|e| e > cs.min(file_len))
                {
                    return Err(Error::Corrupt(format!(
                        "a backing file name of {len} bytes at {at:#x}"
                    )));
                }
                let mut name = vec![0u8; len];
                storage.read_at(at, &mut name)?;
                Some(String::from_utf8(name).map_err(|_| {
                    Error::Unsupported("a backing file name that is not UTF-8".into())
                })?)
            }
        };
        if be32(&h, 32) != 0 {
            return Err(Error::Unsupported("encryption".into()));
        }
        if be32(&h, 60) != 0 {
            return Err(Error::Unsupported("internal snapshots".into()));
        }
        let incompatible = be64(&h, 72);
        if incompatible & 1 != 0 {
            return Err(Error::Unsupported(
                "reference counts left out of date (lazy refcounts): repair it with `qemu-img check -r all`".into(),
            ));
        }
        if incompatible != 0 {
            return Err(Error::Unsupported(format!(
                "incompatible features {incompatible:#x}"
            )));
        }
        if be32(&h, 96) != REFCOUNT_ORDER {
            return Err(Error::Unsupported(format!(
                "reference counts of 2^{} bits",
                be32(&h, 96)
            )));
        }
        let size = be64(&h, 24);
        if !size.is_multiple_of(512) {
            return Err(Error::Unsupported(format!(
                "a disk of {size} bytes, not a multiple of 512"
            )));
        }
        let l2_entries = cs / 8;
        let refblock_entries = cs * 8 / 16;
        let l1_size = be32(&h, 36) as u64;
        let l1_offset = be64(&h, 40);
        if l1_size < size.div_ceil(cs * l2_entries) || l1_size * 8 > MAX_L1_BYTES {
            return Err(Error::Corrupt(format!(
                "an L1 table of {l1_size} entries for a disk of {size} bytes"
            )));
        }
        let in_file = |offset: u64, len: u64| {
            offset.is_multiple_of(cs) && offset.checked_add(len).is_some_and(|e| e <= file_len)
        };
        if l1_size > 0 && !in_file(l1_offset, l1_size * 8) {
            return Err(Error::Corrupt(format!(
                "the L1 table at {l1_offset:#x} is outside the file"
            )));
        }
        let rt_offset = be64(&h, 48);
        let rt_clusters = be32(&h, 56) as u64;
        if rt_clusters == 0
            || rt_clusters * cs > MAX_REFCOUNT_TABLE_BYTES
            || !in_file(rt_offset, rt_clusters * cs)
        {
            return Err(Error::Corrupt(
                "the refcount table is outside the file or empty".into(),
            ));
        }

        let mut raw = vec![0u8; (l1_size * 8) as usize];
        storage.read_at(l1_offset, &mut raw)?;
        let l1: Vec<u64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|e| u64::from_be_bytes(*e))
            .collect();
        for (k, &e) in l1.iter().enumerate() {
            if e & L1_RESERVED != 0 || (e & OFFSET_MASK != 0 && !in_file(e & OFFSET_MASK, cs)) {
                return Err(Error::Corrupt(format!("L1 entry {k} ({e:#x})")));
            }
        }
        let mut raw = vec![0u8; (rt_clusters * cs) as usize];
        storage.read_at(rt_offset, &mut raw)?;
        let refcount_table: Vec<u64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|e| u64::from_be_bytes(*e))
            .collect();
        for (k, &e) in refcount_table.iter().enumerate() {
            if e & RT_RESERVED != 0 || (e != 0 && !in_file(e, cs)) {
                return Err(Error::Corrupt(format!("refcount table entry {k} ({e:#x})")));
            }
        }

        let mut image = Qcow2 {
            storage,
            cluster_bits,
            cluster_size: cs,
            size,
            l2_entries,
            refblock_entries,
            l1,
            l1_offset,
            l1_dirty: false,
            l2_cache: HashMap::new(),
            l2_cache_tables: (L2_CACHE_BYTES / cs).max(4) as usize,
            clock: 0,
            refcount_table,
            refcount_table_offset: rt_offset,
            refcount_table_dirty: false,
            refblocks: HashMap::new(),
            file_len,
            used_end: file_len,
            free_hint: 0,
            pending_free: Vec::new(),
            unflushed: false,
            backing_name,
            backing: None,
        };
        // Features this implementation does not keep up to date (bitmaps, raw external data) are dropped, as the
        // format asks of a writer that does not know them, before anything is written.
        if be64(&h, 88) != 0 {
            image.storage.write_at(88, &0u64.to_be_bytes())?;
            image.storage.flush()?;
        }
        Ok(image)
    }

    /// The size of the virtual disk in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The bytes the file takes.
    pub fn file_size(&self) -> u64 {
        self.file_len
    }

    /// Open the image in `storage` and the images it is over, down the chain: `below` gives the storage of an image
    /// by the name the image above it names it by (none: not given).
    pub fn open_chain(storage: S, below: &mut dyn FnMut(&str) -> Option<S>) -> Result<Self>
    where
        S: Send + 'static,
    {
        Self::open_chain_from(storage, below, 0)
    }

    fn open_chain_from(
        storage: S,
        below: &mut dyn FnMut(&str) -> Option<S>,
        depth: u32,
    ) -> Result<Self>
    where
        S: Send + 'static,
    {
        let mut image = Self::open(storage)?;
        if let Some(name) = image.backing_name.clone() {
            // (a chain that comes round again would never end)
            if depth >= 16 {
                return Err(Error::Unsupported(
                    "images over others more than 16 deep".into(),
                ));
            }
            let Some(s) = below(&name) else {
                return Err(Error::Unsupported(format!(
                    "the image it is over ({name}) is not given"
                )));
            };
            image.set_backing(Box::new(Self::open_chain_from(s, below, depth + 1)?));
        }
        Ok(image)
    }

    /// The name of the image this one is over (its backing file), if any.
    pub fn backing_name(&self) -> Option<&str> {
        self.backing_name.as_deref()
    }

    /// Give the image the one it is over (named by [`backing_name`](Self::backing_name)).
    pub fn set_backing(&mut self, backing: Box<dyn Backing>) {
        self.backing = Some(backing);
    }

    /// Take back the image this one is over.
    pub fn take_backing(&mut self) -> Option<Box<dyn Backing>> {
        self.backing.take()
    }

    /// Bytes of the image below at `offset` (zeros past its end, or with none below).
    fn read_below(&mut self, offset: u64, out: &mut [u8]) -> Result<()> {
        let Some(name) = &self.backing_name else {
            out.fill(0);
            return Ok(());
        };
        let Some(below) = self.backing.as_mut() else {
            return Err(Error::Unsupported(format!(
                "reading without the image below ({name:?}), which was not given"
            )));
        };
        let n = below.size().saturating_sub(offset).min(out.len() as u64) as usize;
        if n > 0 {
            below.read(offset, &mut out[..n])?;
        }
        out[n..].fill(0);
        Ok(())
    }

    /// Give the storage back, without flushing.
    pub fn into_storage(self) -> S {
        self.storage
    }

    #[cfg(test)]
    fn set_l2_cache_tables(&mut self, tables: usize) {
        self.l2_cache_tables = tables;
    }

    fn check_range(&self, offset: u64, len: u64) -> Result<()> {
        match offset.checked_add(len) {
            Some(end) if end <= self.size => Ok(()),
            _ => Err(Error::OutOfRange),
        }
    }

    /// The pieces of a request: (cluster of the virtual disk, offset in it, length).
    fn pieces(&self, offset: u64, len: u64) -> impl Iterator<Item = (u64, u64, u64)> + use<S> {
        let cs = self.cluster_size;
        let bits = self.cluster_bits;
        let end = offset + len;
        let mut at = offset;
        std::iter::from_fn(move || {
            if at >= end {
                return None;
            }
            let (cluster, inner) = (at >> bits, at & (cs - 1));
            let n = (cs - inner).min(end - at);
            at += n;
            Some((cluster, inner, n))
        })
    }

    // The L2 tables.

    /// The cached L2 table of L1 entry `index`, read from the file if needed; None: the entry has no table.
    fn l2_table(&mut self, index: u64) -> Result<Option<&mut L2Table>> {
        self.clock += 1;
        if !self.l2_cache.contains_key(&index) {
            let entry = self.l1[index as usize];
            let offset = entry & OFFSET_MASK;
            if offset == 0 {
                return Ok(None);
            }
            self.make_room_in_l2_cache()?;
            let mut raw = vec![0u8; self.cluster_size as usize];
            self.storage.read_at(offset, &mut raw)?;
            let entries: Vec<u64> = raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|e| u64::from_be_bytes(*e))
                .collect();
            self.l2_cache.insert(
                index,
                L2Table {
                    entries,
                    dirty: false,
                    used: 0,
                },
            );
        }
        let clock = self.clock;
        let table = self.l2_cache.get_mut(&index).unwrap();
        table.used = clock;
        Ok(Some(table))
    }

    fn make_room_in_l2_cache(&mut self) -> Result<()> {
        if self.l2_cache.len() < self.l2_cache_tables {
            return Ok(());
        }
        let (&victim, table) = self.l2_cache.iter().min_by_key(|(_, t)| t.used).unwrap();
        if table.dirty {
            // (a table leaves the cache only when it is in the file, with everything it depends on)
            self.flush()?;
        }
        self.l2_cache.remove(&victim);
        Ok(())
    }

    fn mapping(&mut self, cluster: u64) -> Result<Mapping> {
        let (index, slot) = (
            cluster / self.l2_entries,
            (cluster % self.l2_entries) as usize,
        );
        let cs = self.cluster_size;
        let file_len = self.file_len;
        let Some(table) = self.l2_table(index)? else {
            return Ok(Mapping::Unallocated);
        };
        let e = table.entries[slot];
        if e & COMPRESSED != 0 {
            return Err(Error::Unsupported("compressed clusters".into()));
        }
        if e & L2_RESERVED != 0 {
            return Err(Error::Corrupt(format!(
                "L2 entry for cluster {cluster} ({e:#x})"
            )));
        }
        let offset = e & OFFSET_MASK;
        if offset != 0 && offset.checked_add(cs).is_none_or(|end| end > file_len) {
            return Err(Error::Corrupt(format!(
                "cluster {cluster} maps outside the file ({offset:#x})"
            )));
        }
        Ok(match (offset, e & ZERO != 0) {
            (0, false) => Mapping::Unallocated,
            (0, true) => Mapping::Zero(None),
            (o, true) => Mapping::Zero(Some(o)),
            (o, false) => {
                if e & COPIED == 0 {
                    // (only internal snapshots share clusters, and an image with snapshots is not opened)
                    return Err(Error::Corrupt(format!("cluster {cluster} is shared")));
                }
                Mapping::Data(o)
            }
        })
    }

    /// Make the L2 table that maps a cluster of the virtual disk, if there is none.
    fn ensure_l2_table(&mut self, cluster: u64) -> Result<()> {
        let index = cluster / self.l2_entries;
        if self.l1[index as usize] & OFFSET_MASK == 0 {
            self.make_room_in_l2_cache()?;
            let at = self.allocate()? * self.cluster_size;
            self.l1[index as usize] = at | COPIED;
            self.l1_dirty = true;
            let entries = vec![0u64; self.l2_entries as usize];
            self.l2_cache.insert(
                index,
                L2Table {
                    entries,
                    dirty: true,
                    used: self.clock,
                },
            );
        } else if self.l1[index as usize] & COPIED == 0 {
            return Err(Error::Corrupt(format!(
                "the L2 table of L1 entry {index} is shared"
            )));
        }
        Ok(())
    }

    /// Set the L2 entry of a cluster of the virtual disk, making its L2 table if there is none.
    fn set_mapping(&mut self, cluster: u64, entry: u64) -> Result<()> {
        let (index, slot) = (
            cluster / self.l2_entries,
            (cluster % self.l2_entries) as usize,
        );
        if entry == 0 && self.l1[index as usize] & OFFSET_MASK == 0 {
            // (no table: the cluster is already unallocated)
            return Ok(());
        }
        self.ensure_l2_table(cluster)?;
        let table = self.l2_table(index)?.expect("the table exists");
        table.entries[slot] = entry;
        table.dirty = true;
        Ok(())
    }

    // Reference counts and room in the file.

    fn refblock(&mut self, index: u64) -> Result<Option<&mut RefBlock>> {
        if !self.refblocks.contains_key(&index) {
            let Some(&offset) = self.refcount_table.get(index as usize) else {
                return Ok(None);
            };
            if offset == 0 {
                return Ok(None);
            }
            let mut raw = vec![0u8; self.cluster_size as usize];
            self.storage.read_at(offset, &mut raw)?;
            let counts = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            self.refblocks.insert(
                index,
                RefBlock {
                    counts,
                    dirty: false,
                },
            );
        }
        Ok(self.refblocks.get_mut(&index))
    }

    fn refcount(&mut self, cluster: u64) -> Result<u16> {
        let (index, slot) = (
            cluster / self.refblock_entries,
            (cluster % self.refblock_entries) as usize,
        );
        Ok(self.refblock(index)?.map_or(0, |b| b.counts[slot]))
    }

    fn set_refcount(&mut self, cluster: u64, count: u16) -> Result<()> {
        let (index, slot) = (
            cluster / self.refblock_entries,
            (cluster % self.refblock_entries) as usize,
        );
        let block = self
            .refblock(index)?
            .ok_or_else(|| Error::Corrupt(format!("no refcount block for cluster {cluster}")))?;
        block.counts[slot] = count;
        block.dirty = true;
        Ok(())
    }

    /// A free cluster of the file, now counted as used: its number. The file grows to hold it.
    fn allocate(&mut self) -> Result<u64> {
        loop {
            let c = self.free_hint;
            if self.refcount(c)? != 0 {
                self.free_hint += 1;
                continue;
            }
            let index = c / self.refblock_entries;
            if index as usize >= self.refcount_table.len() {
                return Err(Error::Full);
            }
            if self.refcount_table[index as usize] == 0 {
                // No block counts this range yet, so nothing in it is used: the new block takes its first free
                // cluster and counts itself there.
                let mut counts = vec![0u16; self.refblock_entries as usize];
                counts[(c % self.refblock_entries) as usize] = 1;
                self.refblocks.insert(
                    index,
                    RefBlock {
                        counts,
                        dirty: true,
                    },
                );
                self.refcount_table[index as usize] = c * self.cluster_size;
                self.refcount_table_dirty = true;
                self.grow_file(c)?;
                self.free_hint = c + 1;
                continue;
            }
            self.set_refcount(c, 1)?;
            self.grow_file(c)?;
            self.free_hint = c + 1;
            return Ok(c);
        }
    }

    /// Cluster `c` is now counted as used (it is written whole before anything reads it: data at once, a table when
    /// it leaves the cache).
    fn grow_file(&mut self, c: u64) -> Result<()> {
        let end = (c + 1) * self.cluster_size;
        self.file_len = self.file_len.max(end);
        self.used_end = self.used_end.max(end);
        Ok(())
    }

    // Reading and writing the virtual disk.

    /// Read `buf.len()` bytes of the virtual disk at `offset`.
    pub fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.check_range(offset, buf.len() as u64)?;
        let mut done = 0usize;
        for (cluster, inner, n) in self.pieces(offset, buf.len() as u64) {
            let out = &mut buf[done..done + n as usize];
            match self.mapping(cluster)? {
                Mapping::Data(at) => self.storage.read_at(at + inner, out)?,
                Mapping::Unallocated => {
                    self.read_below((cluster << self.cluster_bits) + inner, out)?
                }
                Mapping::Zero(_) => out.fill(0),
            }
            done += n as usize;
        }
        Ok(())
    }

    /// Write `data` to the virtual disk at `offset`. It is durable after the next [`flush`](Self::flush).
    pub fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        self.check_range(offset, data.len() as u64)?;
        let cs = self.cluster_size;
        let mut done = 0usize;
        for (cluster, inner, n) in self.pieces(offset, data.len() as u64) {
            let piece = &data[done..done + n as usize];
            match self.mapping(cluster)? {
                Mapping::Data(at) => self.storage.write_at(at + inner, piece)?,
                Mapping::Zero(Some(at)) => {
                    // the kept cluster may hold old bytes: all of it is written
                    let mut whole = vec![0u8; cs as usize];
                    whole[inner as usize..(inner + n) as usize].copy_from_slice(piece);
                    self.storage.write_at(at, &whole)?;
                    self.set_mapping(cluster, at | COPIED)?;
                }
                mapping @ (Mapping::Unallocated | Mapping::Zero(None)) => {
                    // the whole cluster (it may hold old bytes, or not be in the file yet): the rest of it as it
                    // read, from the image below or zeros
                    let mut whole = Vec::new();
                    if n != cs {
                        whole = vec![0u8; cs as usize];
                        if mapping == Mapping::Unallocated {
                            self.read_below(cluster << self.cluster_bits, &mut whole)?;
                        }
                        whole[inner as usize..(inner + n) as usize].copy_from_slice(piece);
                    }
                    // (the table first: the file then holds each table before the clusters it maps)
                    self.ensure_l2_table(cluster)?;
                    let at = self.allocate()? * cs;
                    self.storage
                        .write_at(at, if n == cs { piece } else { &whole })?;
                    self.set_mapping(cluster, at | COPIED)?;
                }
            }
            self.unflushed = true;
            done += n as usize;
        }
        Ok(())
    }

    /// Make `len` bytes at `offset` read as zeros. Whole clusters take no room afterwards when `unmap` is set; the
    /// rest is written with zeros.
    pub fn write_zeroes(&mut self, offset: u64, len: u64, unmap: bool) -> Result<()> {
        self.check_range(offset, len)?;
        let cs = self.cluster_size;
        let below = self.backing_name.is_some();
        for (cluster, inner, n) in self.pieces(offset, len) {
            let mapping = self.mapping(cluster)?;
            if n == cs {
                match mapping {
                    // (over an image, a cluster that holds nothing reads as that image: it is marked)
                    Mapping::Unallocated if below => self.set_mapping(cluster, ZERO)?,
                    Mapping::Unallocated | Mapping::Zero(None) => {}
                    Mapping::Zero(Some(at)) | Mapping::Data(at) => {
                        if unmap {
                            self.set_mapping(cluster, ZERO)?;
                            self.pending_free.push(at / cs);
                        } else {
                            self.set_mapping(cluster, at | COPIED | ZERO)?;
                        }
                    }
                }
            } else if let Mapping::Data(at) = mapping {
                self.storage.write_at(at + inner, &vec![0u8; n as usize])?;
                self.unflushed = true;
            } else if mapping == Mapping::Unallocated && below {
                self.write(
                    (cluster << self.cluster_bits) + inner,
                    &vec![0u8; n as usize],
                )?;
            }
        }
        Ok(())
    }

    /// The guest no longer needs `len` bytes at `offset`: the whole clusters among them are given back (and read as
    /// zeros: over an image, they are marked so); parts of clusters are left as they are.
    pub fn discard(&mut self, offset: u64, len: u64) -> Result<()> {
        self.check_range(offset, len)?;
        let cs = self.cluster_size;
        let gone = if self.backing_name.is_some() { ZERO } else { 0 };
        for (cluster, _, n) in self.pieces(offset, len) {
            if n != cs {
                continue;
            }
            match self.mapping(cluster)? {
                Mapping::Unallocated if gone == 0 => {}
                Mapping::Unallocated | Mapping::Zero(None) => self.set_mapping(cluster, gone)?,
                Mapping::Zero(Some(at)) | Mapping::Data(at) => {
                    self.set_mapping(cluster, gone)?;
                    self.pending_free.push(at / cs);
                }
            }
        }
        Ok(())
    }

    /// Make the virtual disk `size` bytes (a multiple of 512, no smaller than now: the end of a disk is not cut off).
    /// The L1 table moves to a larger place if it must; the new table is durable before the header points at it,
    /// and the old one is given back after, so the image reads either way if this stops anywhere. Durable when it
    /// returns.
    pub fn grow(&mut self, size: u64) -> Result<()> {
        if size < self.size {
            return Err(Error::Unsupported("making a disk smaller".into()));
        }
        if size == self.size {
            return Ok(());
        }
        if !size.is_multiple_of(512) || size > MAX_SIZE {
            return Err(Error::Unsupported(format!(
                "a disk of {size} bytes (a multiple of 512, at most {MAX_SIZE})"
            )));
        }
        let cs = self.cluster_size;
        let l1_size = size.div_ceil(cs * self.l2_entries);
        if l1_size * 8 > MAX_L1_BYTES {
            return Err(Error::Unsupported(format!(
                "a disk of {size} bytes with clusters of {cs} bytes"
            )));
        }
        // the refcount table must count every cluster the file may come to need, as `create` sizes it
        let new_clusters = (l1_size * 8).div_ceil(cs);
        let most_clusters = 2 * (size.div_ceil(cs) + l1_size + new_clusters + 16);
        if most_clusters.div_ceil(self.refblock_entries) > self.refcount_table.len() as u64 {
            return Err(Error::Unsupported(format!(
                "growing to {size} bytes: the image's refcount table is too small for it"
            )));
        }
        self.flush()?;
        let old_clusters = (self.l1.len() as u64 * 8).div_ceil(cs);
        let old_offset = self.l1_offset;
        let new_offset = if new_clusters > old_clusters {
            self.allocate_run(new_clusters)? * cs
        } else {
            old_offset
        };
        self.l1.resize(l1_size as usize, 0);
        let mut raw: Vec<u8> = self.l1.iter().flat_map(|e| e.to_be_bytes()).collect();
        raw.resize((new_clusters.max(old_clusters) * cs) as usize, 0);
        self.storage.write_at(new_offset, &raw)?;
        self.write_refcounts()?;
        // the header's size, encryption method (none), L1 size and L1 offset, in one write
        let mut h = [0u8; 24];
        h[0..8].copy_from_slice(&size.to_be_bytes());
        h[12..16].copy_from_slice(&(l1_size as u32).to_be_bytes());
        h[16..24].copy_from_slice(&new_offset.to_be_bytes());
        self.storage.write_at(24, &h)?;
        self.storage.flush()?;
        self.size = size;
        self.l1_offset = new_offset;
        if new_offset != old_offset {
            self.pending_free
                .extend(old_offset / cs..old_offset / cs + old_clusters);
            self.flush()?;
        }
        Ok(())
    }

    /// `n` free clusters in a row, now counted as used: the first one's number.
    fn allocate_run(&mut self, n: u64) -> Result<u64> {
        let mut start = self.allocate()?;
        let mut len = 1;
        while len < n {
            let c = self.allocate()?;
            if c == start + len {
                len += 1;
                continue;
            }
            // (a hole, or a new refcount block in the way: the run starts again after it)
            for k in start..start + len {
                self.set_refcount(k, 0)?;
            }
            start = c;
            len = 1;
        }
        Ok(start)
    }

    /// Make everything written so far durable, metadata included, in the order that keeps the file consistent if
    /// this stops anywhere (see the module's description).
    pub fn flush(&mut self) -> Result<()> {
        self.write_refcounts()?;
        // the L2 tables, then the L1 table that points at new ones
        let mut dirty_tables: Vec<u64> = self
            .l2_cache
            .iter()
            .filter(|(_, t)| t.dirty)
            .map(|(&k, _)| k)
            .collect();
        dirty_tables.sort_unstable();
        if !dirty_tables.is_empty() && self.unflushed {
            // the data first: a table must not point at a cluster whose new bytes are not in the file yet (it would
            // read as whatever the cluster held before)
            self.storage.flush()?;
            self.unflushed = false;
        }
        for index in dirty_tables {
            let offset = self.l1[index as usize] & OFFSET_MASK;
            let table = self.l2_cache.get_mut(&index).unwrap();
            let raw: Vec<u8> = table.entries.iter().flat_map(|e| e.to_be_bytes()).collect();
            table.dirty = false;
            self.storage.write_at(offset, &raw)?;
            self.unflushed = true;
        }
        if self.l1_dirty {
            self.storage.flush()?;
            let raw: Vec<u8> = self.l1.iter().flat_map(|e| e.to_be_bytes()).collect();
            self.storage.write_at(self.l1_offset, &raw)?;
            self.l1_dirty = false;
            self.unflushed = true;
        }
        if self.unflushed {
            self.storage.flush()?;
            self.unflushed = false;
        }
        // Nothing durable points at the freed clusters now: they are counted free, and that is made durable too.
        if !self.pending_free.is_empty() {
            for c in std::mem::take(&mut self.pending_free) {
                let count = self.refcount(c)?;
                if count == 0 {
                    return Err(Error::Corrupt(format!("cluster {c} was freed twice")));
                }
                self.set_refcount(c, count - 1)?;
                self.free_hint = self.free_hint.min(c);
            }
            self.write_refcounts()?;
            self.find_used_end()?;
        }
        // (what is past the used clusters is counted free and pointed at by nothing: it may go at any time)
        if self.file_len > self.used_end {
            self.storage.set_size(self.used_end)?;
            self.file_len = self.used_end;
        }
        Ok(())
    }

    /// Write the refcount blocks (and the refcount table that points at new ones) and make them durable.
    fn write_refcounts(&mut self) -> Result<()> {
        let mut dirty: Vec<u64> = self
            .refblocks
            .iter()
            .filter(|(_, b)| b.dirty)
            .map(|(&k, _)| k)
            .collect();
        if dirty.is_empty() && !self.refcount_table_dirty {
            return Ok(());
        }
        dirty.sort_unstable();
        for index in dirty {
            let offset = self.refcount_table[index as usize];
            let block = self.refblocks.get_mut(&index).unwrap();
            let raw: Vec<u8> = block.counts.iter().flat_map(|c| c.to_be_bytes()).collect();
            block.dirty = false;
            self.storage.write_at(offset, &raw)?;
        }
        if self.refcount_table_dirty {
            // (new blocks first: the table must not point at a block that is not there)
            self.storage.flush()?;
            let raw: Vec<u8> = self
                .refcount_table
                .iter()
                .flat_map(|e| e.to_be_bytes())
                .collect();
            self.storage.write_at(self.refcount_table_offset, &raw)?;
            self.refcount_table_dirty = false;
        }
        self.storage.flush()?;
        self.unflushed = false;
        Ok(())
    }

    /// Where the clusters counted as used end, from the refcounts (after clusters were freed).
    fn find_used_end(&mut self) -> Result<()> {
        let mut last_used = 0u64;
        let blocks: Vec<u64> = (0..self.refcount_table.len() as u64)
            .filter(|&i| self.refcount_table[i as usize] != 0)
            .collect();
        for &index in blocks.iter().rev() {
            let block = self.refblock(index)?.unwrap();
            if let Some(slot) = block.counts.iter().rposition(|&c| c != 0) {
                last_used = index * self.refblock_entries + slot as u64;
                break;
            }
        }
        self.used_end = (last_used + 1) * self.cluster_size;
        Ok(())
    }

    /// Check the image's metadata: every table inside the file and every cluster counted as often as it is used.
    /// Reads the image as it is in the file plus what is cached; call it on an image just opened, or after `flush`.
    pub fn check(&mut self) -> Result<CheckReport> {
        let cs = self.cluster_size;
        let mut report = CheckReport::default();
        let file_clusters = self.file_len.div_ceil(cs);
        let mut used: HashMap<u64, u32> = HashMap::new();
        let mut uses = |at: u64, what: &str, report: &mut CheckReport| {
            if !at.is_multiple_of(cs) || at / cs >= file_clusters {
                report
                    .errors
                    .push(format!("{what} at {at:#x} is outside the file"));
            } else {
                *used.entry(at / cs).or_insert(0) += 1;
            }
        };
        uses(0, "the header", &mut report);
        for k in 0..(self.refcount_table.len() as u64 * 8).div_ceil(cs) {
            uses(
                self.refcount_table_offset + k * cs,
                "the refcount table",
                &mut report,
            );
        }
        for k in 0..(self.l1.len() as u64 * 8).div_ceil(cs) {
            uses(self.l1_offset + k * cs, "the L1 table", &mut report);
        }
        for &offset in self.refcount_table.iter().filter(|&&o| o != 0) {
            uses(offset, "a refcount block", &mut report);
        }
        for index in 0..self.l1.len() as u64 {
            let table_at = self.l1[index as usize] & OFFSET_MASK;
            if table_at == 0 {
                continue;
            }
            uses(table_at, "an L2 table", &mut report);
            let entries = self.l2_table(index)?.unwrap().entries.clone();
            for (slot, e) in entries.into_iter().enumerate() {
                let at = e & OFFSET_MASK;
                if e & (L2_RESERVED | COMPRESSED) != 0 {
                    report
                        .errors
                        .push(format!("L2 entry {slot} of table {index} ({e:#x})"));
                } else if at != 0 {
                    uses(at, "a data cluster", &mut report);
                }
            }
        }
        let highest = used
            .keys()
            .copied()
            .max()
            .unwrap_or(0)
            .max(file_clusters.saturating_sub(1));
        for c in 0..=highest {
            let counted = self.refcount(c)? as u32;
            let refs = used.get(&c).copied().unwrap_or(0);
            if counted < refs {
                report.errors.push(format!(
                    "cluster {c} is used {refs} times but counted {counted}"
                ));
            } else if counted > refs {
                if refs == 0 {
                    report.leaked_clusters += 1;
                } else {
                    report.errors.push(format!(
                        "cluster {c} is used {refs} times but counted {counted}"
                    ));
                }
            }
            if refs > 1 {
                report
                    .errors
                    .push(format!("cluster {c} is used {refs} times"));
            }
        }
        Ok(report)
    }
}
