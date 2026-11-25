//! What the virtio GPU's device (in the VM: `tm_devices::virtio::gpu`) and a renderer (in the machine tab's GPU
//! worker: `tm-gpu-virgl`) agree on. They share plain memory of the device's, inside the VM's memory: the link's words,
//! a ring of commands, the capability sets and the cursor's image. The device puts records into the ring; the
//! renderer takes them in order, runs them, and answers through the link's words (the state, the last fence that
//! passed, the cursor's shape) and the capability sets it fills.
//!
//! This is the one definition of that memory's layout; both sides use it.
#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

/// The words of the link. The device writes HEAD and DOORBELL; the renderer TAIL, STATE, FENCE_DONE and
/// CURSOR_SHAPE.
pub mod word {
    pub const RING_ADDR: usize = 0;
    pub const RING_SIZE: usize = 1;
    pub const HEAD: usize = 2;
    pub const TAIL: usize = 3;
    /// moves whenever the device puts something into the ring (the renderer waits on it)
    pub const DOORBELL: usize = 4;
    /// the renderer: [`super::STARTING`], [`super::READY`] (the capability sets filled) or [`super::FAILED`]
    pub const STATE: usize = 5;
    pub const CAPS_ADDR: usize = 6;
    pub const CAPS_SIZE: usize = 7;
    /// the last fence that passed (the renderer's fences pass in order)
    pub const FENCE_DONE: usize = 8;
    pub const CURSOR_ADDR: usize = 9;
    /// moves whenever the renderer has read a cursor image back
    pub const CURSOR_SHAPE: usize = 10;
    pub const COUNT: usize = 16;
}

/// The renderer's states (the STATE word).
pub const STARTING: u32 = 0;
pub const READY: u32 = 1;
pub const FAILED: u32 = 2;

/// What a ring record asks of the renderer. A record: its header ([`HEADER`]: length in bytes, a multiple of 8; op;
/// whether a fence follows the command (1); the fence's id; the fence's context), then the op's words and bytes. A
/// record that would not fit before the ring's end is preceded by WRAP, which fills the rest.
pub mod op {
    pub const WRAP: u32 = 0;
    /// ctx, name length, the name's bytes
    pub const CTX_CREATE: u32 = 1;
    /// ctx
    pub const CTX_DESTROY: u32 = 2;
    /// ctx, resource
    pub const CTX_ATTACH: u32 = 3;
    pub const CTX_DETACH: u32 = 4;
    /// resource, target, format, bind, width, height, depth, array size, last level, samples, flags (virglrenderer's
    /// `virgl_renderer_resource_create_args`, in its order)
    pub const RESOURCE_CREATE: u32 = 5;
    /// resource
    pub const RESOURCE_UNREF: u32 = 6;
    /// resource, entries, then (address, length) for each (a `struct iovec` on wasm32)
    pub const ATTACH_BACKING: u32 = 7;
    /// resource
    pub const DETACH_BACKING: u32 = 8;
    /// resource, ctx, level, stride, layer stride, box (x, y, z, w, h, d), offset (low, high)
    pub const TRANSFER_TO_HOST: u32 = 9;
    pub const TRANSFER_FROM_HOST: u32 = 10;
    /// ctx, length, the command stream's bytes
    pub const SUBMIT: u32 = 11;
    /// resource (0: off), x, y, width, height
    pub const SCANOUT: u32 = 13;
    /// resource, x, y, width, height
    pub const FLUSH: u32 = 14;
    /// resource: read the cursor's image back
    pub const CURSOR: u32 = 15;
    /// the driver reset the device: the renderer drops everything
    pub const RESET: u32 = 16;
}

/// A record's header in bytes: length, op, fenced, fence, the fence's context.
pub const HEADER: usize = 20;

/// The capability sets the renderer fills: [`CAPSETS`] sets, numbered from 1. Their memory: each set's version and
/// size (two words per set), then the sets one after another, each from a word.
pub const CAPSETS: usize = 2;

/// Where capability set `id` (1-based) starts, in words, given each set's size in bytes.
pub fn capset_at(sizes: &[usize; CAPSETS], id: usize) -> usize {
    2 * CAPSETS + sizes[..id - 1].iter().map(|s| s.div_ceil(4)).sum::<usize>()
}

/// The cursor's image: 64 x 64 pixels, B, G, R, A.
pub const CURSOR_SIDE: usize = 64;

/// The device's side of the ring: put a record, with the fence (id, context) to follow it if any. False: no room
/// yet (the renderer has not caught up). The caller rings the doorbell's waiters (on wasm32,
/// `memory.atomic.notify` on [`word::DOORBELL`]).
pub fn push(
    words: &[AtomicU32],
    ring: &mut [u8],
    op: u32,
    fence: Option<(u32, u32)>,
    args: &[u32],
    bytes: &[u8],
) -> bool {
    let size = ring.len();
    let len = (HEADER + 4 * args.len() + bytes.len()).next_multiple_of(8);
    let head = words[word::HEAD].load(Ordering::Relaxed);
    let tail = words[word::TAIL].load(Ordering::Acquire);
    let used = head.wrapping_sub(tail) as usize;
    let at = head as usize % size;
    let to_end = size - at;
    let wrap = len > to_end;
    if used + len + if wrap { to_end } else { 0 } > size {
        return false;
    }
    let mut head = head;
    if wrap {
        ring[at..at + 4].copy_from_slice(&(to_end as u32).to_le_bytes());
        ring[at + 4..at + 8].copy_from_slice(&op::WRAP.to_le_bytes());
        head = head.wrapping_add(to_end as u32);
    }
    let at = head as usize % size;
    let r = &mut ring[at..at + len];
    let (fenced, id, ctx) = fence.map_or((0, 0, 0), |(id, ctx)| (1, id, ctx));
    for (k, w) in [len as u32, op, fenced, id, ctx]
        .iter()
        .chain(args)
        .enumerate()
    {
        r[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    let b = HEADER + 4 * args.len();
    r[b..b + bytes.len()].copy_from_slice(bytes);
    words[word::HEAD].store(head.wrapping_add(len as u32), Ordering::Release);
    words[word::DOORBELL].fetch_add(1, Ordering::Release);
    true
}

/// A record the renderer took from the ring.
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    bytes: &'a [u8],
}

impl<'a> Record<'a> {
    fn header(&self, k: usize) -> u32 {
        u32::from_le_bytes(self.bytes[4 * k..4 * k + 4].try_into().unwrap())
    }
    pub fn op(&self) -> u32 {
        self.header(1)
    }
    /// the fence (id, context) to make after the command
    pub fn fence(&self) -> Option<(u32, u32)> {
        (self.header(2) != 0).then(|| (self.header(3), self.header(4)))
    }
    /// The op's word `k`.
    pub fn arg(&self, k: usize) -> u32 {
        let at = HEADER + 4 * k;
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }
    /// What follows the header: the op's words and bytes.
    pub fn body(&self) -> &'a [u8] {
        &self.bytes[HEADER..]
    }
    /// The bytes after the op's first `words` words.
    pub fn bytes_after(&self, words: usize) -> &'a [u8] {
        &self.bytes[HEADER + 4 * words..]
    }
}

/// The renderer's side of the ring, over the link at `words` (whose ring is at its RING_ADDR).
pub struct Reader<'a> {
    words: &'a [AtomicU32],
    ring: *const u8,
    size: usize,
}

impl<'a> Reader<'a> {
    /// # Safety
    /// `words` is a link the device made: its ring's address and size are memory this side can read, which the
    /// device writes only beyond the published head.
    pub unsafe fn new(words: &'a [AtomicU32]) -> Reader<'a> {
        let ring = words[word::RING_ADDR].load(Ordering::Acquire) as usize as *const u8;
        let size = words[word::RING_SIZE].load(Ordering::Acquire) as usize;
        // SAFETY: as the caller promises
        unsafe { Reader::over(words, ring, size) }
    }

    /// The reader of a ring given by its address and size (where the link's words cannot hold the address).
    ///
    /// # Safety
    /// As [`Reader::new`], for `ring`.
    pub unsafe fn over(words: &'a [AtomicU32], ring: *const u8, size: usize) -> Reader<'a> {
        Reader { words, ring, size }
    }

    /// Whether the ring has records not taken.
    pub fn pending(&self) -> bool {
        self.words[word::HEAD].load(Ordering::Acquire)
            != self.words[word::TAIL].load(Ordering::Relaxed)
    }

    /// Take every record the device has published, in order, each given to `run` (WRAP records are skipped); each
    /// one's room goes back to the device once `run` returns.
    pub fn take(&mut self, mut run: impl FnMut(Record<'_>)) -> usize {
        let head = self.words[word::HEAD].load(Ordering::Acquire);
        let mut tail = self.words[word::TAIL].load(Ordering::Relaxed);
        let mut n = 0;
        while tail != head {
            let at = tail as usize % self.size;
            // SAFETY: published records are between the tail and the head, which the device no longer writes
            let len =
                unsafe { (self.ring.add(at) as *const u32).read_unaligned() }.to_le() as usize;
            let bytes = unsafe { core::slice::from_raw_parts(self.ring.add(at), len) };
            let record = Record { bytes };
            if record.op() != op::WRAP {
                run(record);
                n += 1;
            }
            tail = tail.wrapping_add(len as u32);
            self.words[word::TAIL].store(tail, Ordering::Release);
        }
        n
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn link() -> Vec<AtomicU32> {
        (0..word::COUNT).map(|_| AtomicU32::new(0)).collect()
    }

    /// What the device puts is what the renderer takes, in order, across the ring's end, and a full ring refuses.
    #[test]
    fn records_go_through_in_order() {
        let mut ring = std::vec![0u8; 256];
        let words = link();
        let mut seen = Vec::new();
        for round in 0..20u32 {
            assert!(push(
                &words,
                &mut ring,
                op::SUBMIT,
                Some((round, 7)),
                &[3, 5],
                b"abcde"
            ));
            assert!(push(&words, &mut ring, op::FLUSH, None, &[round], &[]));
            let mut r = unsafe { Reader::over(&words, ring.as_ptr(), ring.len()) };
            r.take(|rec| {
                seen.push((
                    rec.op(),
                    rec.fence(),
                    rec.arg(0),
                    rec.body().get(8..13).map(<[u8]>::to_vec),
                ))
            });
            assert!(!r.pending());
        }
        assert_eq!(seen.len(), 40);
        assert_eq!(
            seen[38],
            (op::SUBMIT, Some((19, 7)), 3, Some(b"abcde".to_vec()))
        );
        assert_eq!(seen[39].0, op::FLUSH);
        assert_eq!(seen[39].2, 19);
        // without the renderer taking them, the ring fills up and refuses
        let mut pushed = 0;
        while push(&words, &mut ring, op::FLUSH, None, &[0], &[]) {
            pushed += 1;
        }
        assert!(pushed > 0 && pushed <= 256 / 24);
    }

    #[test]
    fn capability_sets_follow_their_headers() {
        assert_eq!(capset_at(&[10, 8], 1), 4);
        assert_eq!(capset_at(&[10, 8], 2), 4 + 3);
    }
}
