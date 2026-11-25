//! The device's side of what it shares with the renderer in the machine tab's GPU worker: plain memory of the
//! device's (it lives as long as the device), laid out as `tm_gpu_link` says: the link's words, the ring the device
//! puts records into, the capability sets the renderer fills and the cursor's image it reads back. What goes into the
//! ring is `context`'s; this only hands it over.

use std::sync::atomic::{AtomicU32, Ordering};

use tm_gpu_link::word as link;

/// The ring's size: a command stream the guest submits fits in it (Mesa's virgl sends at most 256 KiB at once).
const RING: usize = 8 << 20;
/// The capability sets' memory, in words.
const CAPS_WORDS: usize = 2048;
const CURSOR_WORDS: usize = tm_gpu_link::CURSOR_SIDE * tm_gpu_link::CURSOR_SIDE;

/// The memory shared with the renderer. Its addresses do not change while the device lives.
pub struct Link {
    words: Box<[AtomicU32]>,
    ring: Box<[u8]>,
    caps: Box<[AtomicU32]>,
    cursor: Box<[AtomicU32]>,
}

impl Link {
    pub fn new() -> Link {
        let words: Box<[AtomicU32]> = (0..link::COUNT).map(|_| AtomicU32::new(0)).collect();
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

    pub fn word(&self, k: usize) -> u32 {
        self.words[k].load(Ordering::Acquire)
    }

    /// Put a record into the ring, with the fence (id, context) to follow it if any. False: no room yet (the worker
    /// has not caught up).
    pub fn push(
        &mut self,
        op: u32,
        fence: Option<(u32, u32)>,
        words: &[u32],
        bytes: &[u8],
    ) -> bool {
        if !tm_gpu_link::push(&self.words, &mut self.ring, op, fence, words, bytes) {
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        unsafe {
            // (the renderer's worker waits on the doorbell with Atomics.waitAsync)
            core::arch::wasm32::memory_atomic_notify(
                self.words[link::DOORBELL].as_ptr() as *mut i32,
                1,
            );
        }
        true
    }

    /// A capability set the renderer filled: its version and bytes. None: not filled yet, or no such set.
    pub fn capset(&self, id: u32) -> Option<(u32, Vec<u8>)> {
        let id = id as usize;
        if self.word(link::STATE) != tm_gpu_link::READY || !(1..=tm_gpu_link::CAPSETS).contains(&id)
        {
            return None;
        }
        let w = |k: usize| self.caps[k].load(Ordering::Acquire);
        let sizes: [usize; tm_gpu_link::CAPSETS] = core::array::from_fn(|k| w(2 * k + 1) as usize);
        let (version, size, at) = (
            w(2 * (id - 1)),
            sizes[id - 1],
            tm_gpu_link::capset_at(&sizes, id),
        );
        let words = size.div_ceil(4);
        if at + words > CAPS_WORDS {
            return None;
        }
        let mut bytes: Vec<u8> = (at..at + words).flat_map(|k| w(k).to_le_bytes()).collect();
        bytes.truncate(size);
        Some((version, bytes))
    }

    /// The largest record the ring takes (half of it: one always fits behind another).
    pub fn largest(&self) -> usize {
        RING / 2
    }

    /// the last fence the renderer passed
    pub fn fence_done(&self) -> u32 {
        self.word(link::FENCE_DONE)
    }

    /// moves whenever the renderer has read a cursor image back
    pub fn cursor_shape(&self) -> u32 {
        self.word(link::CURSOR_SHAPE)
    }

    pub fn cursor_image(&self) -> *const u8 {
        self.cursor.as_ptr() as *const u8
    }

    /// where the link's words are, for the renderer
    pub fn words(&self) -> *const AtomicU32 {
        self.words.as_ptr()
    }

    /// (for tests: the link as the renderer sees it)
    #[cfg(test)]
    pub fn test_view(&self) -> (&[AtomicU32], &[u8], &[AtomicU32]) {
        (&self.words, &self.ring, &self.caps)
    }
}
