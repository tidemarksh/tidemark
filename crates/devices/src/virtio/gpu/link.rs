//! The device's side of a link with one renderer in the machine tab's GPU worker (`tm_gpu_link`): commands put into
//! its ring, its events taken, its capability sets and state read. Both renderers run inside the VM's memory
//! (design/memory-ja.md): a link is this device's own memory, which the page hands to the renderer.

use tm_gpu_link::{Event, Fence, Local, Shared, word};

pub struct Link {
    local: Local,
    /// the link's memory (aligned to 8; it lives as long as the device)
    #[allow(dead_code)]
    memory: Box<[u64]>,
}

impl Link {
    /// A new link, in the VM's memory.
    pub fn local() -> Link {
        let mut memory = vec![0u64; tm_gpu_link::SIZE / 8].into_boxed_slice();
        // SAFETY: the boxed memory, aligned to 8, kept with the link
        let local = unsafe { Local::new(memory.as_mut_ptr() as *mut u8) };
        Link { local, memory }
    }

    /// Tell the renderer where the pool of the memory it shares with the guest is (in the guest's memory) and how big
    /// (before it starts).
    pub fn set_pool(&self, at: u64, size: u64) {
        let l = &self.local;
        l.store(word::POOL_AT, at as u32);
        l.store(word::POOL_AT + 1, (at >> 32) as u32);
        l.store(word::POOL_SIZE, size as u32);
        l.store(word::POOL_SIZE + 1, (size >> 32) as u32);
    }

    /// Where the link is in the VM's memory, for the page to hand the renderer.
    pub fn base(&self) -> *const u8 {
        self.local.base() as *const u8
    }

    /// The renderer's state.
    pub fn state(&self) -> u32 {
        self.local.load(word::STATE)
    }

    /// Put a command into the ring, with its fence if any. False: no room yet (the renderer has not caught up).
    pub fn push(&self, op: u32, fence: Option<Fence>, args: &[u32], bytes: &[u8]) -> bool {
        tm_gpu_link::push(&self.local, op, fence, args, bytes)
    }

    /// Take the events the renderer posted, in order.
    pub fn events(&self, f: impl FnMut(Event)) {
        tm_gpu_link::take_events(&self.local, f)
    }

    /// Capability set `id`, once the renderer has filled its sets: its version and bytes. None: not filled yet, or
    /// the renderer has no such set.
    pub fn capset(&self, id: u32) -> Option<(u32, Vec<u8>)> {
        if self.state() != tm_gpu_link::READY {
            return None;
        }
        let mut out = vec![0u8; tm_gpu_link::CAPS_SIZE];
        let (version, size) = tm_gpu_link::capset(&self.local, id, &mut out)?;
        out.truncate(size);
        Some((version, out))
    }

    /// The largest record the ring takes (half of it: one always fits behind another).
    pub fn largest(&self) -> usize {
        tm_gpu_link::RING_SIZE / 2
    }

    /// Moves whenever the renderer has read a cursor image back.
    pub fn cursor_shape(&self) -> u32 {
        self.local.load(word::CURSOR_SHAPE)
    }

    /// Where the cursor's image is.
    pub fn cursor_image(&self) -> *const u8 {
        // SAFETY: within the link
        unsafe { self.base().add(tm_gpu_link::CURSOR) }
    }

    /// (for tests: the link as the renderer sees it)
    #[cfg(test)]
    pub fn test_local(&self) -> &Local {
        &self.local
    }
}
