//! What the virtio GPU's device (in the VM: `tm_devices::virtio::gpu`) and a renderer (in the machine tab's GPU
//! worker: `tm-gpu-virgl`, the Vulkan renderer) agree on: a link, one region of memory laid out as this crate says.
//! The device puts records into its command ring; the renderer takes them in order, runs them, and answers through
//! its event ring (fences that passed, blobs it mapped), the capability sets it fills, the state word, and the
//! cursor's image.
//!
//! Both renderers run inside the VM's memory, so a link is memory both sides reach as their
//! own: the device makes it, and the page hands its address to the renderer. What the renderers share with the guest
//! (guest pages, the Vulkan pool) is in the guest's memory: the link names it by its place there. Either side reaches the link through
//! [`Shared`]; the ring operations are written once over it.
#![no_std]
#![cfg_attr(target_family = "wasm", feature(stdarch_wasm_atomic_wait))]

use core::sync::atomic::{AtomicU32, Ordering};

/// The words at the link's start. The device writes HEAD, DOORBELL and EVENT_TAIL; the renderer TAIL, STATE,
/// EVENT_HEAD and CURSOR_SHAPE.
pub mod word {
    /// where the device has written the command ring to (bytes, wrapping)
    pub const HEAD: usize = 0;
    /// where the renderer has taken the command ring from
    pub const TAIL: usize = 1;
    /// moves whenever the device puts something into the command ring (the renderer waits on it)
    pub const DOORBELL: usize = 2;
    /// the renderer: [`super::STARTING`], [`super::READY`] (its capability sets filled) or [`super::FAILED`]
    pub const STATE: usize = 3;
    /// where the renderer has written the event ring to (events, wrapping)
    pub const EVENT_HEAD: usize = 4;
    /// where the device has taken the event ring from
    pub const EVENT_TAIL: usize = 5;
    /// moves whenever the renderer has read a cursor image back
    pub const CURSOR_SHAPE: usize = 6;
    /// (the Vulkan renderer's link) the pool the memory it shares with the guest comes from (its host visible memory,
    /// vkr's rings): where it is in the guest's memory (low, high) and its size (low, high). The device writes them
    /// before the renderer starts, and places what the guest maps of it at the guest's BAR as RAM.
    pub const POOL_AT: usize = 7;
    pub const POOL_SIZE: usize = 9;
    pub const COUNT: usize = 16;
}

/// The renderer's states (the STATE word).
pub const STARTING: u32 = 0;
pub const READY: u32 = 1;
pub const FAILED: u32 = 2;

/// The link's layout (bytes from its start).
pub const WORDS: usize = 0;
/// The capability sets the renderer offers: their count, then for each its id, version, size and where its bytes are
/// (from the link's start); the bytes after.
pub const CAPS: usize = 64;
pub const CAPS_SIZE: usize = 8192;
/// The most capability sets a renderer offers.
pub const MAX_CAPSETS: usize = 4;
/// The cursor's image: [`CURSOR_SIDE`] x [`CURSOR_SIDE`] pixels, B, G, R, A.
pub const CURSOR: usize = CAPS + CAPS_SIZE;
pub const CURSOR_SIDE: usize = 64;
/// The event ring: [`EVENTS_COUNT`] events of [`EVENT`] bytes.
pub const EVENTS: usize = CURSOR + 4 * CURSOR_SIDE * CURSOR_SIDE;
pub const EVENT: usize = 32;
pub const EVENTS_COUNT: usize = 2048;
/// The command ring: a command stream the guest submits fits in it (Mesa's virgl sends at most 256 KiB at once).
pub const RING: usize = EVENTS + EVENT * EVENTS_COUNT;
pub const RING_SIZE: usize = 8 << 20;
/// The link's size.
pub const SIZE: usize = RING + RING_SIZE;

/// What a command record asks of the renderer. A record: its header ([`HEADER`] bytes: length in bytes, a multiple
/// of 8; op; the fence's flags; the fence's id, low and high; the context), then the op's words and bytes. A record
/// that would not fit before the ring's end is preceded by WRAP, which fills the rest.
pub mod op {
    pub const WRAP: u32 = 0;
    /// ctx, capability set (0: the renderer's first), name length, the name's bytes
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
    /// resource, entries, then (address's low half, high half, length) for each (where the pages are in the guest's
    /// memory)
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
    /// resource, ctx, blob memory, blob flags, blob id (low, high), size (low, high), entries, then (address,
    /// length) for each (the guest's pages, for blob memory GUEST and HOST3D_GUEST; the renderer's addresses)
    pub const RESOURCE_CREATE_BLOB: u32 = 17;
    /// resource: say where the blob is ([`super::event::MAPPED`])
    pub const MAP_BLOB: u32 = 18;
    /// resource
    pub const UNMAP_BLOB: u32 = 19;
    /// (to the OpenGL renderer) resource, address (low, high), size (low, high): a Vulkan blob the guest's OpenGL
    /// context uses (a dma-buf it imported), in the guest's memory (the Vulkan pool): the renderer reads it from there
    pub const SHARE_BLOB: u32 = 20;
    /// (to the OpenGL renderer, the machine stopped and every command before it run) count, then for each resource
    /// its id, target, format, width, height, depth, array size, last level, samples: write their contents to the
    /// save's file ([`super::event::SAVED`])
    pub const SAVE: u32 = 21;
    /// as [`SAVE`]: read their contents back from the save's file, into the resources made again before it
    /// ([`super::event::LOADED`])
    pub const LOAD: u32 = 22;
}

/// A command record's header in bytes.
pub const HEADER: usize = 24;

/// The fence a command asks for: made after the command, on its timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    pub id: u64,
    pub ctx: u32,
    /// the context's ring (`VIRTIO_GPU_FLAG_INFO_RING_IDX`); None: the device's one timeline
    pub ring: Option<u8>,
}

impl Fence {
    /// As the header's flags word.
    fn flags(this: Option<Fence>) -> u32 {
        match this {
            None => 0,
            Some(Fence { ring: None, .. }) => 1,
            Some(Fence { ring: Some(r), .. }) => 1 | 2 | (r as u32) << 8,
        }
    }
}

/// What an event says to the device. An event: its kind, then 7 words.
pub mod event {
    /// a fence passed: ctx, ring flag (1: the ring below; 0: the device's one timeline), ring, id (low, high); a fence
    /// stands for every earlier one of its timeline
    pub const FENCE: u32 = 1;
    /// a blob's place: resource, address in the guest's memory (low, high), size (low, high), and 1 (or 0: it cannot
    /// be mapped)
    pub const MAPPED: u32 = 2;
    /// a blob was made: its place, as [`MAPPED`] says it (said whether or not it is mapped: another renderer may read
    /// it from there)
    pub const PLACED: u32 = 3;
    /// the resources' contents are in the save's file: 1 (or 0: they could not be written, and why is in the log), the
    /// bytes written (low, high)
    pub const SAVED: u32 = 4;
    /// the resources' contents were read back: 1 (or 0)
    pub const LOADED: u32 = 5;
}

/// Where a link is, as either side reaches it: the words and bytes at offsets from its start.
pub trait Shared {
    /// word `k`, as the other side last stored it (acquire)
    fn load(&self, k: usize) -> u32;
    /// (release)
    fn store(&self, k: usize, v: u32);
    /// word `k` plus `v` (release), and the waiters on it woken
    fn ring(&self, k: usize);
    /// bytes at `at`
    fn write(&self, at: usize, bytes: &[u8]);
    fn read(&self, at: usize, out: &mut [u8]);
}

/// A link in this side's own memory, at `base`.
pub struct Local {
    base: *mut u8,
}

// SAFETY: the words are atomics; the bytes are written by one side and read by the other only past what was published
unsafe impl Send for Local {}
unsafe impl Sync for Local {}

impl Local {
    /// # Safety
    /// `base` is [`SIZE`] bytes of memory both sides share, aligned to 8, that live as long as this.
    pub unsafe fn new(base: *mut u8) -> Local {
        Local { base }
    }
    pub fn base(&self) -> *mut u8 {
        self.base
    }
    fn word(&self, k: usize) -> &AtomicU32 {
        // SAFETY: the link's words, aligned
        unsafe { &*(self.base.add(WORDS + 4 * k) as *const AtomicU32) }
    }
}

impl Shared for Local {
    fn load(&self, k: usize) -> u32 {
        self.word(k).load(Ordering::Acquire)
    }
    fn store(&self, k: usize, v: u32) {
        self.word(k).store(v, Ordering::Release)
    }
    fn ring(&self, k: usize) {
        self.word(k).fetch_add(1, Ordering::Release);
        #[cfg(target_family = "wasm")]
        // SAFETY: an aligned word of shared memory
        unsafe {
            core::arch::wasm32::memory_atomic_notify(self.word(k).as_ptr() as *mut i32, u32::MAX);
        }
    }
    fn write(&self, at: usize, bytes: &[u8]) {
        // SAFETY: within the link (the callers keep to its layout)
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.add(at), bytes.len()) }
    }
    fn read(&self, at: usize, out: &mut [u8]) {
        // SAFETY: as in write
        unsafe { core::ptr::copy_nonoverlapping(self.base.add(at), out.as_mut_ptr(), out.len()) }
    }
}

/// The device's side of the command ring: put a record, with its fence if any. False: no room yet (the renderer has
/// not caught up). The doorbell rings.
pub fn push(link: &impl Shared, op: u32, fence: Option<Fence>, args: &[u32], bytes: &[u8]) -> bool {
    let len = (HEADER + 4 * args.len() + bytes.len()).next_multiple_of(8);
    let head = link.load(word::HEAD);
    let tail = link.load(word::TAIL);
    let used = head.wrapping_sub(tail) as usize;
    let at = head as usize % RING_SIZE;
    let to_end = RING_SIZE - at;
    let wrap = len > to_end;
    if used + len + if wrap { to_end } else { 0 } > RING_SIZE {
        return false;
    }
    let mut head = head;
    if wrap {
        let mut w = [0u8; 8];
        w[..4].copy_from_slice(&(to_end as u32).to_le_bytes());
        w[4..].copy_from_slice(&op::WRAP.to_le_bytes());
        link.write(RING + at, &w);
        head = head.wrapping_add(to_end as u32);
    }
    let at = RING + head as usize % RING_SIZE;
    let f = fence.map_or((0, 0), |f| (f.id, f.ctx));
    let header = [
        len as u32,
        op,
        Fence::flags(fence),
        f.0 as u32,
        (f.0 >> 32) as u32,
        f.1,
    ];
    let mut words = [0u8; HEADER + 4 * 32];
    let n = header.len() + args.len().min(32);
    for (k, w) in header.iter().chain(args.iter().take(32)).enumerate() {
        words[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    link.write(at, &words[..4 * n]);
    // (records with more than 32 words: the rest after)
    for (k, w) in args.iter().enumerate().skip(32) {
        link.write(at + HEADER + 4 * k, &w.to_le_bytes());
    }
    link.write(at + HEADER + 4 * args.len(), bytes);
    link.store(word::HEAD, head.wrapping_add(len as u32));
    link.ring(word::DOORBELL);
    true
}

/// A record the renderer took from the command ring.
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
    /// the fence to make after the command
    pub fn fence(&self) -> Option<Fence> {
        let flags = self.header(2);
        (flags & 1 != 0).then(|| Fence {
            id: self.header(3) as u64 | (self.header(4) as u64) << 32,
            ctx: self.header(5),
            ring: (flags & 2 != 0).then_some((flags >> 8) as u8),
        })
    }
    /// The op's word `k` (0 past the record's end).
    pub fn arg(&self, k: usize) -> u32 {
        let at = HEADER + 4 * k;
        self.bytes
            .get(at..at + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    /// What follows the header: the op's words and bytes.
    pub fn body(&self) -> &'a [u8] {
        &self.bytes[HEADER..]
    }
    /// The bytes after the op's first `words` words.
    pub fn bytes_after(&self, words: usize) -> &'a [u8] {
        self.bytes.get(HEADER + 4 * words..).unwrap_or(&[])
    }
}

/// The renderer's side of the command ring, over its own memory.
pub struct Reader<'a> {
    link: &'a Local,
}

impl<'a> Reader<'a> {
    pub fn new(link: &'a Local) -> Reader<'a> {
        Reader { link }
    }

    /// Whether the ring has records not taken.
    pub fn pending(&self) -> bool {
        self.link.load(word::HEAD) != self.link.load(word::TAIL)
    }

    /// Take every record the device has published, in order, each given to `run` (WRAP records are skipped); each
    /// one's room goes back to the device once `run` returns.
    pub fn take(&mut self, mut run: impl FnMut(Record<'_>)) -> usize {
        let head = self.link.load(word::HEAD);
        let mut tail = self.link.load(word::TAIL);
        let mut n = 0;
        while tail != head {
            let at = RING + tail as usize % RING_SIZE;
            // SAFETY: published records are between the tail and the head, which the device no longer writes
            let base = unsafe { self.link.base().add(at) };
            let len = u32::from_le(unsafe { (base as *const u32).read() }) as usize;
            let record = Record {
                bytes: unsafe { core::slice::from_raw_parts(base, len) },
            };
            if record.op() != op::WRAP {
                run(record);
                n += 1;
            }
            tail = tail.wrapping_add(len as u32);
            self.link.store(word::TAIL, tail);
        }
        n
    }
}

/// An event: its kind and words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u32,
    pub args: [u32; 7],
}

impl Event {
    /// A fence that passed.
    pub fn fence(fence: Fence) -> Event {
        let (flag, ring) = fence.ring.map_or((0, 0), |r| (1, r as u32));
        Event {
            kind: event::FENCE,
            args: [
                fence.ctx,
                flag,
                ring,
                fence.id as u32,
                (fence.id >> 32) as u32,
                0,
                0,
            ],
        }
    }
    /// The fence a FENCE event says passed.
    pub fn as_fence(&self) -> Option<Fence> {
        (self.kind == event::FENCE).then(|| Fence {
            ctx: self.args[0],
            ring: (self.args[1] != 0).then_some(self.args[2] as u8),
            id: self.args[3] as u64 | (self.args[4] as u64) << 32,
        })
    }
    /// A blob's place (None: it cannot be mapped).
    pub fn mapped(resource: u32, place: Option<(u64, u64)>) -> Event {
        Event::place(event::MAPPED, resource, place)
    }

    /// A new blob's place.
    pub fn placed(resource: u32, place: Option<(u64, u64)>) -> Event {
        Event::place(event::PLACED, resource, place)
    }

    fn place(kind: u32, resource: u32, place: Option<(u64, u64)>) -> Event {
        let (addr, size, ok) = place.map_or((0, 0, 0), |(a, s)| (a, s, 1));
        Event {
            kind,
            args: [
                resource,
                addr as u32,
                (addr >> 32) as u32,
                size as u32,
                (size >> 32) as u32,
                ok,
                0,
            ],
        }
    }

    /// A save's or a load's end ([`event::SAVED`], [`event::LOADED`]): whether it went, and the bytes written.
    pub fn done(kind: u32, ok: bool, bytes: u64) -> Event {
        Event {
            kind,
            args: [ok as u32, bytes as u32, (bytes >> 32) as u32, 0, 0, 0, 0],
        }
    }

    /// What a [`Event::done`] says: whether it went, and the bytes.
    pub fn as_done(&self) -> (bool, u64) {
        (
            self.args[0] != 0,
            self.args[1] as u64 | (self.args[2] as u64) << 32,
        )
    }

    /// A [`event::MAPPED`] or [`event::PLACED`] event's resource, and its place (address, size) if it has one.
    pub fn as_place(&self) -> (u32, Option<(u64, u64)>) {
        let a = &self.args;
        let addr = a[1] as u64 | (a[2] as u64) << 32;
        let size = a[3] as u64 | (a[4] as u64) << 32;
        (a[0], (a[5] != 0).then_some((addr, size)))
    }
}

/// The renderer's side of the event ring: post an event. False: no room yet (the device has not caught up).
pub fn post(link: &impl Shared, e: Event) -> bool {
    let head = link.load(word::EVENT_HEAD);
    let tail = link.load(word::EVENT_TAIL);
    if head.wrapping_sub(tail) as usize >= EVENTS_COUNT {
        return false;
    }
    let mut b = [0u8; EVENT];
    for (k, w) in core::iter::once(e.kind).chain(e.args).enumerate() {
        b[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    link.write(EVENTS + EVENT * (head as usize % EVENTS_COUNT), &b);
    link.store(word::EVENT_HEAD, head.wrapping_add(1));
    true
}

/// The device's side of the event ring: take every event the renderer has posted, in order.
pub fn take_events(link: &impl Shared, mut f: impl FnMut(Event)) {
    let head = link.load(word::EVENT_HEAD);
    let mut tail = link.load(word::EVENT_TAIL);
    while tail != head {
        let mut b = [0u8; EVENT];
        link.read(EVENTS + EVENT * (tail as usize % EVENTS_COUNT), &mut b);
        let w = |k: usize| u32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap());
        f(Event {
            kind: w(0),
            args: core::array::from_fn(|k| w(k + 1)),
        });
        tail = tail.wrapping_add(1);
        link.store(word::EVENT_TAIL, tail);
    }
}

/// A capability set as the renderer offers it: its id, version and bytes.
pub struct Capset<'a> {
    pub id: u32,
    pub version: u32,
    pub bytes: &'a [u8],
}

/// The renderer fills its capability sets. False: they do not fit.
pub fn fill_capsets(link: &impl Shared, sets: &[Capset<'_>]) -> bool {
    let mut at = CAPS + 4 + 16 * MAX_CAPSETS;
    if sets.len() > MAX_CAPSETS {
        return false;
    }
    for (k, s) in sets.iter().enumerate() {
        if at + s.bytes.len() > CAPS + CAPS_SIZE {
            return false;
        }
        link.write(at, s.bytes);
        let entry = [s.id, s.version, s.bytes.len() as u32, at as u32];
        for (j, w) in entry.iter().enumerate() {
            link.write(CAPS + 4 + 16 * k + 4 * j, &w.to_le_bytes());
        }
        at = (at + s.bytes.len()).next_multiple_of(4);
    }
    link.write(CAPS, &(sets.len() as u32).to_le_bytes());
    true
}

/// The device reads capability set `id` the renderer filled: its version, and its bytes into `out` (their length
/// returned). None: no such set.
pub fn capset(link: &impl Shared, id: u32, out: &mut [u8]) -> Option<(u32, usize)> {
    let word = |at: usize| {
        let mut b = [0u8; 4];
        link.read(at, &mut b);
        u32::from_le_bytes(b)
    };
    let count = (word(CAPS) as usize).min(MAX_CAPSETS);
    (0..count).find_map(|k| {
        let e = CAPS + 4 + 16 * k;
        if word(e) != id {
            return None;
        }
        let (version, size, at) = (word(e + 4), word(e + 8) as usize, word(e + 12) as usize);
        if at < CAPS || at + size > CAPS + CAPS_SIZE || size > out.len() {
            return None;
        }
        link.read(at, &mut out[..size]);
        Some((version, size))
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// A link in a test's memory.
    fn link() -> (Vec<u64>, Local) {
        let mut v = std::vec![0u64; SIZE / 8];
        let l = unsafe { Local::new(v.as_mut_ptr() as *mut u8) };
        (v, l)
    }

    /// What the device puts is what the renderer takes, in order, across the ring's end, and a full ring refuses.
    #[test]
    fn records_go_through_in_order() {
        let (_mem, l) = link();
        let big = std::vec![7u8; RING_SIZE / 3];
        let mut seen = Vec::new();
        for round in 0..10u32 {
            let f = Fence {
                id: (round as u64) << 33 | 5,
                ctx: 7,
                ring: (round % 2 == 1).then_some(3),
            };
            assert!(push(&l, op::SUBMIT, Some(f), &[3, big.len() as u32], &big));
            assert!(push(&l, op::FLUSH, None, &[round], &[]));
            let mut r = Reader::new(&l);
            r.take(|rec| {
                seen.push((rec.op(), rec.fence(), rec.arg(0), rec.bytes_after(2).len()));
            });
            assert!(!r.pending());
        }
        assert_eq!(seen.len(), 20);
        let f = Fence {
            id: 9 << 33 | 5,
            ctx: 7,
            ring: Some(3),
        };
        assert_eq!(seen[18].0, op::SUBMIT);
        assert_eq!(seen[18].1, Some(f));
        assert!(seen[18].3 >= big.len());
        assert_eq!((seen[19].0, seen[19].1, seen[19].2), (op::FLUSH, None, 9));
        // without the renderer taking them, the ring fills up and refuses
        let mut pushed = 0;
        while push(&l, op::SUBMIT, None, &[0], &big) {
            pushed += 1;
        }
        assert_eq!(pushed, 2);
    }

    /// Long records keep their words past the 32 written at once.
    #[test]
    fn long_records_keep_every_word() {
        let (_mem, l) = link();
        let args: Vec<u32> = (0..100).collect();
        assert!(push(&l, op::ATTACH_BACKING, None, &args, &[]));
        Reader::new(&l).take(|rec| assert!((0..100).all(|k| rec.arg(k) == k as u32)));
    }

    #[test]
    fn events_go_through_in_order_and_fill_up() {
        let (_mem, l) = link();
        let f = Fence {
            id: 1 << 40,
            ctx: 2,
            ring: Some(9),
        };
        assert!(post(&l, Event::fence(f)));
        assert!(post(&l, Event::mapped(5, Some((0x3_1234_0000, 1 << 33)))));
        let mut seen = Vec::new();
        take_events(&l, |e| seen.push(e));
        assert_eq!(seen[0].as_fence(), Some(f));
        assert_eq!(seen[1], Event::mapped(5, Some((0x3_1234_0000, 1 << 33))));
        // (an address in the VM's 64-bit memory, past 4 GiB)
        assert_eq!(seen[1].as_place(), (5, Some((0x3_1234_0000, 1 << 33))));
        assert_eq!(Event::mapped(1, None).as_place(), (1, None));
        for _ in 0..EVENTS_COUNT {
            assert!(post(&l, Event::mapped(1, None)));
        }
        assert!(!post(&l, Event::mapped(1, None)));
    }

    #[test]
    fn capability_sets_are_found_by_id() {
        let (_mem, l) = link();
        let sets = [
            Capset {
                id: 1,
                version: 1,
                bytes: &[1, 2, 3],
            },
            Capset {
                id: 4,
                version: 0,
                bytes: &[9; 300],
            },
        ];
        assert!(fill_capsets(&l, &sets));
        let mut out = [0u8; 1024];
        assert_eq!(capset(&l, 1, &mut out), Some((1, 3)));
        assert_eq!(&out[..3], &[1, 2, 3]);
        assert_eq!(capset(&l, 4, &mut out), Some((0, 300)));
        assert_eq!(capset(&l, 2, &mut out), None);
    }
}
