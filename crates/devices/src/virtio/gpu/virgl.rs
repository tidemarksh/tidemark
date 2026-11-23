//! The virtio GPU's 3D mode (virtio 1.2, 5.7: VIRTIO_GPU_F_VIRGL), as QEMU's `virtio-gpu-gl`: once the guest's driver
//! takes the feature, every control command goes to virglrenderer, which runs in the machine tab's GPU worker on the
//! VM's own memory (design/gpu-ja.md 8). The device checks each command and puts it into a ring the worker reads, in
//! order; a command is answered at once, except one with a fence, answered when the renderer's fence has passed, and
//! the capability sets, answered once the worker has filled them.
//!
//! What the device and the worker share is plain memory of the device's (it lives as long as the device): the link's
//! words, the ring, the capability sets and the cursor's image. Its layout is the worker's too
//! (packages/runtime/src/vm/gpu-worker.ts).
//!
//! The renderer reads and writes the resources' guest pages itself (their module addresses), as a real GPU's DMA does:
//! unlike the other devices it does not go through `PhysMem`, so an engine does not hear of those writes (read-backs
//! into buffers the guest's driver allocated, never into code it runs).

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};

use tm_memory::PhysMem;

/// The words of the link. The device writes HEAD and DOORBELL; the worker TAIL, STATE, FENCE_DONE and CURSOR_SHAPE.
pub mod link {
    pub const RING_ADDR: usize = 0;
    pub const RING_SIZE: usize = 1;
    pub const HEAD: usize = 2;
    pub const TAIL: usize = 3;
    /// moves whenever the device puts something into the ring (the worker waits on it)
    pub const DOORBELL: usize = 4;
    /// the worker: 0 starting, 1 ready (the capability sets filled), 2 failed
    pub const STATE: usize = 5;
    pub const CAPS_ADDR: usize = 6;
    pub const CAPS_SIZE: usize = 7;
    /// the last fence that passed (the renderer's fences pass in order)
    pub const FENCE_DONE: usize = 8;
    pub const CURSOR_ADDR: usize = 9;
    /// moves whenever the worker has read a cursor image back
    pub const CURSOR_SHAPE: usize = 10;
    pub const WORDS: usize = 16;
}

/// What a ring record asks of the worker. A record: its length in bytes (a multiple of 8), its op, whether a fence
/// follows the command (1) and the fence's id and context, then the op's words and bytes. A record that would not fit
/// before the ring's end is preceded by WRAP, which fills the rest.
pub mod op {
    pub const WRAP: u32 = 0;
    /// ctx, name length, the name's bytes
    pub const CTX_CREATE: u32 = 1;
    /// ctx
    pub const CTX_DESTROY: u32 = 2;
    /// ctx, resource
    pub const CTX_ATTACH: u32 = 3;
    pub const CTX_DETACH: u32 = 4;
    /// resource, target, format, bind, width, height, depth, array size, last level, samples, flags
    pub const RESOURCE_CREATE: u32 = 5;
    /// resource
    pub const RESOURCE_UNREF: u32 = 6;
    /// resource, entries, then (module address, length) for each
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

/// The ring's size: a command stream the guest submits fits in it (Mesa's virgl sends at most 256 KiB at once).
const RING: usize = 8 << 20;
/// A record's header: length, op, fenced, fence, fence's context.
const RECORD: usize = 20;
/// The capability sets: four words (each set's version and size), then the sets.
const CAPS_WORDS: usize = 2048;
/// The cursor's image, 64 x 64.
const CURSOR_WORDS: usize = 64 * 64;

/// The memory shared with the worker. Its addresses do not change while the device lives.
pub struct Link {
    words: Box<[AtomicU32]>,
    ring: Box<[u8]>,
    caps: Box<[AtomicU32]>,
    cursor: Box<[AtomicU32]>,
}

impl Link {
    fn new() -> Link {
        let words: Box<[AtomicU32]> = (0..link::WORDS).map(|_| AtomicU32::new(0)).collect();
        let ring = vec![0u8; RING].into_boxed_slice();
        let caps: Box<[AtomicU32]> = (0..CAPS_WORDS).map(|_| AtomicU32::new(0)).collect();
        let cursor: Box<[AtomicU32]> = (0..CURSOR_WORDS).map(|_| AtomicU32::new(0)).collect();
        let addr = |p: *const u8| p as usize as u32;
        words[link::RING_ADDR].store(addr(ring.as_ptr()), Ordering::Relaxed);
        words[link::RING_SIZE].store(RING as u32, Ordering::Relaxed);
        words[link::CAPS_ADDR].store(addr(caps.as_ptr() as *const u8), Ordering::Relaxed);
        words[link::CAPS_SIZE].store((CAPS_WORDS * 4) as u32, Ordering::Relaxed);
        words[link::CURSOR_ADDR].store(addr(cursor.as_ptr() as *const u8), Ordering::Relaxed);
        Link {
            words,
            ring,
            caps,
            cursor,
        }
    }

    fn word(&self, k: usize) -> u32 {
        self.words[k].load(Ordering::Acquire)
    }

    /// Put a record into the ring, with the fence (id, context) to follow it if any. False: no room yet (the worker
    /// has not caught up).
    fn push(&mut self, op: u32, fence: Option<(u32, u32)>, words: &[u32], bytes: &[u8]) -> bool {
        let len = (RECORD + 4 * words.len() + bytes.len()).next_multiple_of(8);
        let head = self.words[link::HEAD].load(Ordering::Relaxed);
        let tail = self.words[link::TAIL].load(Ordering::Acquire);
        let used = head.wrapping_sub(tail) as usize;
        let at = head as usize % RING;
        let to_end = RING - at;
        let wrap = len > to_end;
        if used + len + if wrap { to_end } else { 0 } > RING {
            return false;
        }
        let mut head = head;
        if wrap {
            self.ring[at..at + 4].copy_from_slice(&(to_end as u32).to_le_bytes());
            self.ring[at + 4..at + 8].copy_from_slice(&op::WRAP.to_le_bytes());
            head = head.wrapping_add(to_end as u32);
        }
        let at = head as usize % RING;
        let r = &mut self.ring[at..at + len];
        let (fenced, id, ctx) = fence.map_or((0, 0, 0), |(id, ctx)| (1, id, ctx));
        for (k, w) in [len as u32, op, fenced, id, ctx]
            .iter()
            .chain(words)
            .enumerate()
        {
            r[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
        let b = RECORD + 4 * words.len();
        r[b..b + bytes.len()].copy_from_slice(bytes);
        self.words[link::HEAD].store(head.wrapping_add(len as u32), Ordering::Release);
        self.words[link::DOORBELL].fetch_add(1, Ordering::Release);
        #[cfg(target_arch = "wasm32")]
        unsafe {
            // (the worker waits on the doorbell with Atomics.waitAsync)
            core::arch::wasm32::memory_atomic_notify(
                self.words[link::DOORBELL].as_ptr() as *mut i32,
                1,
            );
        }
        true
    }

    /// A capability set the worker filled: its version and bytes. None: not filled yet, or no such set.
    fn capset(&self, id: u32) -> Option<(u32, Vec<u8>)> {
        if self.word(link::STATE) != 1 || !(1..=2).contains(&id) {
            return None;
        }
        let w = |k: usize| self.caps[k].load(Ordering::Acquire);
        let size1 = w(1) as usize;
        let (version, size, at) = if id == 1 {
            (w(0), size1, 4)
        } else {
            (w(2), w(3) as usize, 4 + size1.div_ceil(4))
        };
        let words = size.div_ceil(4);
        if at + words > CAPS_WORDS {
            return None;
        }
        let mut bytes: Vec<u8> = (at..at + words).flat_map(|k| w(k).to_le_bytes()).collect();
        bytes.truncate(size);
        Some((version, bytes))
    }
}

/// A request taken from the control queue, not answered yet.
pub(super) struct Held {
    pub head: u16,
    pub chain: Vec<(u64, u32, bool)>,
    pub request: Vec<u8>,
}

/// What became of a held request.
pub(super) enum Outcome {
    /// answer it now
    Reply(Vec<u8>),
    /// answer it when this fence has passed
    Fenced(u32, Vec<u8>),
    /// it cannot go yet (no room in the ring, or the capability sets are not filled): it and those after it wait
    Wait,
}

pub(super) struct Virgl {
    pub link: Link,
    /// requests taken, in order, not handled yet
    pub pending: VecDeque<Held>,
    /// requests handled, waiting for their fence
    pub fenced: VecDeque<(u32, Held, Vec<u8>)>,
    /// the renderer's contexts and resources (the guest's ids)
    pub contexts: BTreeSet<u32>,
    pub resources: BTreeSet<u32>,
    /// the scanout, if it shows one of the renderer's resources: the resource and the rectangle
    pub scanout: Option<(u32, super::Rect)>,
    /// a reset to tell the worker, before anything else
    pub reset: bool,
}

impl Virgl {
    pub fn new() -> Virgl {
        Virgl {
            link: Link::new(),
            pending: VecDeque::new(),
            fenced: VecDeque::new(),
            contexts: BTreeSet::new(),
            resources: BTreeSet::new(),
            scanout: None,
            reset: false,
        }
    }

    /// The driver reset the device: what was taken is dropped, and the renderer is told to drop everything.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.fenced.clear();
        self.contexts.clear();
        self.resources.clear();
        self.scanout = None;
        self.reset = true;
    }

    /// (for tests: the link as the worker sees it)
    #[cfg(test)]
    pub fn test_link(&self) -> (&[AtomicU32], &[u8], &[AtomicU32]) {
        (&self.link.words, &self.link.ring, &self.link.caps)
    }

    pub fn fence_done(&self) -> u32 {
        self.link.word(link::FENCE_DONE)
    }

    pub fn cursor_shape(&self) -> u32 {
        self.link.word(link::CURSOR_SHAPE)
    }

    pub fn cursor_image(&self) -> *const u8 {
        self.link.cursor.as_ptr() as *const u8
    }

    pub fn link_words(&self) -> *const AtomicU32 {
        self.link.words.as_ptr()
    }

    /// Tell the worker a pending reset. False: no room yet.
    pub fn send_reset(&mut self) -> bool {
        if self.reset && self.link.push(op::RESET, None, &[], &[]) {
            self.reset = false;
        }
        !self.reset
    }

    /// Read a cursor image back (best effort: without room, the cursor keeps its last image).
    pub fn cursor(&mut self, resource: u32) {
        let _ = self.link.push(op::CURSOR, None, &[resource], &[]);
    }

    /// Handle one control request in 3D mode.
    pub fn handle(&mut self, req: &[u8], mem: &PhysMem) -> Outcome {
        use super::*;
        if req.len() < HEADER {
            return Outcome::Reply(response(req, RESP_ERR_UNSPEC, &[]));
        }
        let body = &req[HEADER..];
        let ctx = le32(req, 16);
        // (a fence's id is the renderer's 32 bits, as QEMU gives it)
        let fence = (le32(req, 4) & FLAG_FENCE != 0).then(|| (le64(req, 8) as u32, ctx));
        let err = |kind: u32| Outcome::Reply(response(req, kind, &[]));
        // what goes to the worker: (op, words, bytes)
        let send: (u32, Vec<u32>, &[u8]) = match le32(req, 0) {
            CMD_GET_CAPSET_INFO => {
                let index = le32(body, 0);
                if index > 1 {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                let Some((version, bytes)) = self.link.capset(index + 1) else {
                    return Outcome::Wait;
                };
                let mut p = Vec::with_capacity(16);
                for v in [index + 1, version, bytes.len() as u32, 0] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                return Outcome::Reply(response(req, RESP_OK_CAPSET_INFO, &p));
            }
            CMD_GET_CAPSET => {
                let (id, version) = (le32(body, 0), le32(body, 4));
                if !(1..=2).contains(&id) {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                let Some((max, bytes)) = self.link.capset(id) else {
                    return Outcome::Wait;
                };
                if version > max {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                return Outcome::Reply(response(req, RESP_OK_CAPSET, &bytes));
            }
            CMD_CTX_CREATE => {
                let nlen = le32(body, 0).min(64);
                let name = body.get(8..8 + nlen as usize).unwrap_or(&[]);
                if ctx == 0 || self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                (op::CTX_CREATE, vec![ctx, name.len() as u32], name)
            }
            CMD_CTX_DESTROY => {
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                (op::CTX_DESTROY, vec![ctx], &[])
            }
            c @ (CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE) => {
                let id = le32(body, 0);
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let o = if c == CMD_CTX_ATTACH_RESOURCE {
                    op::CTX_ATTACH
                } else {
                    op::CTX_DETACH
                };
                (o, vec![ctx, id], &[])
            }
            CMD_RESOURCE_CREATE_3D => {
                let w: Vec<u32> = (0..11).map(|k| le32(body, 4 * k)).collect();
                if w[0] == 0 || self.resources.contains(&w[0]) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::RESOURCE_CREATE, w, &[])
            }
            CMD_RESOURCE_CREATE_2D => {
                // (a 2D resource is a 2D texture the renderer keeps, as QEMU's virgl makes it: a render target, its
                // first row the image's top)
                let (id, format, width, height) =
                    (le32(body, 0), le32(body, 4), le32(body, 8), le32(body, 12));
                if id == 0 || self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                const PIPE_TEXTURE_2D: u32 = 2;
                const VIRGL_BIND_RENDER_TARGET: u32 = 1 << 1;
                const VIRGL_RESOURCE_Y_0_TOP: u32 = 1;
                (
                    op::RESOURCE_CREATE,
                    vec![
                        id,
                        PIPE_TEXTURE_2D,
                        format,
                        VIRGL_BIND_RENDER_TARGET,
                        width,
                        height,
                        1,
                        1,
                        0,
                        0,
                        VIRGL_RESOURCE_Y_0_TOP,
                    ],
                    &[],
                )
            }
            CMD_RESOURCE_UNREF => {
                let id = le32(body, 0);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::RESOURCE_UNREF, vec![id], &[])
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (id, n) = (le32(body, 0), le32(body, 4));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if n > MAX_ENTRIES || body.len() < 8 + 16 * n as usize {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                // each entry as the module address of its pages (one RAM region each, in the module's 4 GiB)
                let base = mem.host_ptr() as usize as u64;
                let mut words = vec![id, n];
                for k in 0..n as usize {
                    let (addr, len) = (le64(body, 8 + 16 * k), le32(body, 16 + 16 * k));
                    let Some(at) = mem.locate(addr, len as u64) else {
                        return err(RESP_ERR_INVALID_PARAMETER);
                    };
                    let host = base + at;
                    if host + len as u64 > u32::MAX as u64 {
                        return err(RESP_ERR_INVALID_PARAMETER);
                    }
                    words.extend([host as u32, len]);
                }
                (op::ATTACH_BACKING, words, &[])
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let id = le32(body, 0);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::DETACH_BACKING, vec![id], &[])
            }
            c @ (CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D) => {
                // box (x, y, z, w, h, d), offset, resource, level, stride, layer stride
                let id = le32(body, 32);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let offset = le64(body, 24);
                let mut w = vec![id, ctx, le32(body, 36), le32(body, 40), le32(body, 44)];
                w.extend((0..6).map(|k| le32(body, 4 * k)));
                w.extend([offset as u32, (offset >> 32) as u32]);
                let o = if c == CMD_TRANSFER_TO_HOST_3D {
                    op::TRANSFER_TO_HOST
                } else {
                    op::TRANSFER_FROM_HOST
                };
                (o, w, &[])
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let (r, offset, id) = (Rect::read(body), le64(body, 16), le32(body, 24));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (
                    op::TRANSFER_TO_HOST,
                    vec![
                        id,
                        0,
                        0,
                        0,
                        0,
                        r.x,
                        r.y,
                        0,
                        r.width,
                        r.height,
                        1,
                        offset as u32,
                        (offset >> 32) as u32,
                    ],
                    &[],
                )
            }
            CMD_SUBMIT_3D => {
                let size = le32(body, 0) as usize;
                let Some(stream) = body.get(8..8 + size) else {
                    return err(RESP_ERR_INVALID_PARAMETER);
                };
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                if 16 + stream.len() > RING / 2 {
                    return err(RESP_ERR_OUT_OF_MEMORY);
                }
                (op::SUBMIT, vec![ctx, size as u32], stream)
            }
            CMD_SET_SCANOUT => {
                let (r, scanout, id) = (Rect::read(body), le32(body, 16), le32(body, 20));
                if scanout != 0 {
                    return err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                if id != 0 && !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::SCANOUT, vec![id, r.x, r.y, r.width, r.height], &[])
            }
            CMD_RESOURCE_FLUSH => {
                let (r, id) = (Rect::read(body), le32(body, 16));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::FLUSH, vec![id, r.x, r.y, r.width, r.height], &[])
            }
            _ => return err(RESP_ERR_UNSPEC),
        };
        let (o, words, bytes) = send;
        if !self.link.push(o, fence, &words, bytes) {
            return Outcome::Wait;
        }
        // what the device keeps track of, now that the command went
        match o {
            op::CTX_CREATE => {
                self.contexts.insert(ctx);
            }
            op::CTX_DESTROY => {
                self.contexts.remove(&ctx);
            }
            op::RESOURCE_CREATE => {
                self.resources.insert(words[0]);
            }
            op::RESOURCE_UNREF => {
                self.resources.remove(&words[0]);
                if self.scanout.is_some_and(|(s, _)| s == words[0]) {
                    self.scanout = None;
                }
            }
            op::SCANOUT => {
                self.scanout = (words[0] != 0).then(|| {
                    (
                        words[0],
                        Rect {
                            x: words[1],
                            y: words[2],
                            width: words[3],
                            height: words[4],
                        },
                    )
                });
            }
            _ => {}
        }
        let reply = response(req, RESP_OK_NODATA, &[]);
        match fence {
            Some((id, _)) => Outcome::Fenced(id, reply),
            None => Outcome::Reply(reply),
        }
    }
}
