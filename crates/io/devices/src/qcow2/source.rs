//! Reading a qcow2 image made elsewhere, to import it: versions 2 and 3, clusters of
//! 512 bytes to 2 MiB, compressed clusters (zlib and zstd), zero clusters, any reference count width (they are not
//! read). Only the image's current state is read; internal snapshots are left out.
//!
//! Refused, with the reason: a backing file, encryption, an external data file, extended L2 entries, an image marked
//! corrupt, features it does not know.

use super::{Error, MAGIC, OFFSET_MASK, Result, Storage, be32, be64};

/// L2 entries: the cluster is compressed.
const COMPRESSED: u64 = 1 << 62;
/// L2 entries (version 3): the cluster reads as zeros.
const ZERO: u64 = 1;
/// The largest L1 table read (an L1 of 4 Mi entries maps 2 PiB with 64 KiB clusters).
const MAX_L1_BYTES: u64 = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    Zlib,
    Zstd,
}

pub struct Source<S: Storage> {
    storage: S,
    cluster_bits: u32,
    size: u64,
    l1: Vec<u64>,
    compression: Compression,
    snapshots: u32,
    file_len: u64,
    /// the last L2 table read: its L1 index and entries
    l2: Option<(u64, Vec<u64>)>,
}

impl<S: Storage> Source<S> {
    pub fn open(mut storage: S) -> Result<Self> {
        let file_len = storage.size()?;
        if file_len < 72 {
            return Err(Error::Corrupt("the file is shorter than a header".into()));
        }
        let mut h = vec![0u8; 112.min(file_len as usize)];
        storage.read_at(0, &mut h)?;
        if be32(&h, 0) != MAGIC {
            return Err(Error::Corrupt(
                "not a qcow2 image (wrong magic number)".into(),
            ));
        }
        let version = be32(&h, 4);
        if version != 2 && version != 3 {
            return Err(Error::Unsupported(format!("version {version}")));
        }
        let cluster_bits = be32(&h, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(Error::Corrupt(format!(
                "clusters of 2^{cluster_bits} bytes"
            )));
        }
        if be64(&h, 8) != 0 {
            return Err(Error::Unsupported(
                "a backing file (convert it into a single image first, with `qemu-img convert`)"
                    .into(),
            ));
        }
        if be32(&h, 32) != 0 {
            return Err(Error::Unsupported("encryption".into()));
        }
        let mut compression = Compression::Zlib;
        if version == 3 {
            let incompatible = be64(&h, 72);
            let header_length = be32(&h, 100) as usize;
            if incompatible & (1 << 1) != 0 {
                return Err(Error::Corrupt("the image is marked corrupt".into()));
            }
            if incompatible & (1 << 2) != 0 {
                return Err(Error::Unsupported("an external data file".into()));
            }
            if incompatible & (1 << 4) != 0 {
                return Err(Error::Unsupported(
                    "extended L2 entries (subclusters)".into(),
                ));
            }
            if incompatible & (1 << 3) != 0 {
                if header_length <= 104 || h.len() <= 104 {
                    return Err(Error::Corrupt(
                        "a compression type without its field".into(),
                    ));
                }
                compression = match h[104] {
                    0 => Compression::Zlib,
                    1 => Compression::Zstd,
                    t => return Err(Error::Unsupported(format!("compression type {t}"))),
                };
            }
            // (bit 0, refcounts out of date: they are not read)
            let unknown = incompatible & !0b1_1111;
            if unknown != 0 {
                return Err(Error::Unsupported(format!(
                    "incompatible features {unknown:#x}"
                )));
            }
        }
        let cs = 1u64 << cluster_bits;
        let size = be64(&h, 24);
        let l1_size = be32(&h, 36) as u64;
        let l1_offset = be64(&h, 40);
        let l2_entries = cs / 8;
        if l1_size < size.div_ceil(cs * l2_entries) || l1_size * 8 > MAX_L1_BYTES {
            return Err(Error::Corrupt(format!(
                "an L1 table of {l1_size} entries for a disk of {size} bytes"
            )));
        }
        if l1_size > 0
            && l1_offset
                .checked_add(l1_size * 8)
                .is_none_or(|e| e > file_len)
        {
            return Err(Error::Corrupt(format!(
                "the L1 table at {l1_offset:#x} is outside the file"
            )));
        }
        let mut raw = vec![0u8; (l1_size * 8) as usize];
        storage.read_at(l1_offset, &mut raw)?;
        let l1 = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|e| u64::from_be_bytes(*e))
            .collect();
        Ok(Source {
            storage,
            cluster_bits,
            size,
            l1,
            compression,
            snapshots: be32(&h, 60),
            file_len,
            l2: None,
        })
    }

    /// The size of the virtual disk in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn cluster_size(&self) -> u64 {
        1 << self.cluster_bits
    }

    /// The internal snapshots the image has (left out of what is read).
    pub fn snapshots(&self) -> u32 {
        self.snapshots
    }

    /// Read cluster `index` of the virtual disk into `buf` (a cluster's size). False: it reads as zeros (unallocated
    /// or a zero cluster), and `buf` is not touched.
    pub fn read_cluster(&mut self, index: u64, buf: &mut [u8]) -> Result<bool> {
        let cs = self.cluster_size();
        let l2_entries = cs / 8;
        let (l1_index, slot) = (index / l2_entries, (index % l2_entries) as usize);
        let Some(&l1e) = self.l1.get(l1_index as usize) else {
            return Err(Error::OutOfRange);
        };
        let table_at = l1e & OFFSET_MASK;
        if table_at == 0 {
            return Ok(false);
        }
        if self.l2.as_ref().is_none_or(|(i, _)| *i != l1_index) {
            if table_at.checked_add(cs).is_none_or(|e| e > self.file_len) {
                return Err(Error::Corrupt(format!(
                    "the L2 table of L1 entry {l1_index} is outside the file"
                )));
            }
            let mut raw = vec![0u8; cs as usize];
            self.storage.read_at(table_at, &mut raw)?;
            let entries = raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|e| u64::from_be_bytes(*e))
                .collect();
            self.l2 = Some((l1_index, entries));
        }
        let e = self.l2.as_ref().unwrap().1[slot];
        if e & COMPRESSED != 0 {
            self.read_compressed(index, e, buf)?;
            return Ok(true);
        }
        let at = e & OFFSET_MASK;
        if e & ZERO != 0 || at == 0 {
            return Ok(false);
        }
        if at.checked_add(cs).is_none_or(|end| end > self.file_len) {
            return Err(Error::Corrupt(format!(
                "cluster {index} maps outside the file ({at:#x})"
            )));
        }
        self.storage.read_at(at, &mut buf[..cs as usize])?;
        Ok(true)
    }

    fn read_compressed(&mut self, index: u64, e: u64, buf: &mut [u8]) -> Result<()> {
        // (the descriptor: the offset in the low x bits, then the number of further 512-byte sectors)
        let x = 62 - (self.cluster_bits - 8);
        let at = e & ((1u64 << x) - 1);
        let sectors = ((e >> x) & ((1u64 << (self.cluster_bits - 8)) - 1)) + 1;
        let len = (sectors * 512 - (at & 511)).min(self.file_len.saturating_sub(at));
        if at >= self.file_len || len == 0 {
            return Err(Error::Corrupt(format!(
                "compressed cluster {index} is outside the file"
            )));
        }
        let mut input = vec![0u8; len as usize];
        self.storage.read_at(at, &mut input)?;
        let out = &mut buf[..self.cluster_size() as usize];
        let done = match self.compression {
            Compression::Zlib => inflate(&input, out),
            Compression::Zstd => unzstd(&input, out),
        };
        match done {
            Some(n) if n == out.len() => Ok(()),
            _ => Err(Error::Corrupt(format!(
                "compressed cluster {index} does not decompress to a cluster"
            ))),
        }
    }
}

/// An image read through [`Source`] as the image another is over (any qcow2 image it reads: compressed clusters,
/// version 2; one made here or elsewhere, as it came). The last cluster read is kept, for the small reads of a guest.
pub struct SourceBelow<S: Storage> {
    source: Source<S>,
    /// the cluster in `buf`, and whether it holds data (else it reads as zeros)
    cluster: Option<(u64, bool)>,
    buf: Vec<u8>,
}

impl<S: Storage> SourceBelow<S> {
    pub fn new(source: Source<S>) -> Self {
        let cs = source.cluster_size() as usize;
        SourceBelow {
            source,
            cluster: None,
            buf: vec![0u8; cs],
        }
    }
}

impl<S: Storage + Send> super::Backing for SourceBelow<S> {
    fn size(&self) -> u64 {
        self.source.size()
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<()> {
        let cs = self.source.cluster_size();
        let mut done = 0usize;
        while done < out.len() {
            let at = offset + done as u64;
            let (index, inner) = (at / cs, (at % cs) as usize);
            let n = (cs as usize - inner).min(out.len() - done);
            if self.cluster.is_none_or(|(i, _)| i != index) {
                // (forgotten first: a cluster that fails to read is not kept)
                self.cluster = None;
                let data = self.source.read_cluster(index, &mut self.buf)?;
                self.cluster = Some((index, data));
            }
            let piece = &mut out[done..done + n];
            if self.cluster.is_some_and(|(_, data)| data) {
                piece.copy_from_slice(&self.buf[inner..inner + n]);
            } else {
                piece.fill(0);
            }
            done += n;
        }
        Ok(())
    }
}

/// Raw deflate (as QEMU writes it: no zlib header) into `out`; the bytes written. Input past the stream's end (the
/// rest of the last sector) is ignored.
fn inflate(input: &[u8], out: &mut [u8]) -> Option<usize> {
    use miniz_oxide::inflate::TINFLStatus;
    use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
    let mut d = DecompressorOxide::new();
    let flags = inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, _, written) = decompress(&mut d, input, out, 0, flags);
    matches!(status, TINFLStatus::Done | TINFLStatus::HasMoreOutput).then_some(written)
}

/// One zstd frame into `out`; the bytes written. What follows the frame (the rest of the last sector) is ignored.
fn unzstd(input: &[u8], out: &mut [u8]) -> Option<usize> {
    use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
    let mut decoder = FrameDecoder::new();
    let mut src = input;
    decoder.reset(&mut src).ok()?;
    decoder
        .decode_blocks(&mut src, BlockDecodingStrategy::All)
        .ok()?;
    let data = decoder.collect()?;
    let n = data.len().min(out.len());
    out[..n].copy_from_slice(&data[..n]);
    (data.len() <= out.len()).then_some(n)
}
