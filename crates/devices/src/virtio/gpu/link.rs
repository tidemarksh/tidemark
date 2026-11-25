//! The device's side of a link with one renderer in the machine tab's GPU worker (`tm_gpu_link`): commands put into
//! its ring, its events taken, its capability sets and state read. Where the link lives is hidden behind
//! `tm_gpu_link::Shared`: the OpenGL renderer's in the VM's memory (this device's own, which the renderer runs in), the
//! Vulkan renderer's in that renderer's memory, reached through [`RendererMemory`].

use std::sync::Arc;

use tm_gpu_link::{Event, Fence, Local, Shared, word};

/// A renderer's memory, as the device reaches it (the host gives it: in the browser, the Vulkan renderer's shared
/// memory, which the page made; in tests, a buffer). Addresses are the renderer's.
pub trait RendererMemory: Send + Sync {
    fn read(&self, addr: u32, out: &mut [u8]);
    fn write(&self, addr: u32, data: &[u8]);
    /// an aligned word, as the renderer last stored it (acquire)
    fn load(&self, addr: u32) -> u32;
    /// (release)
    fn store(&self, addr: u32, v: u32);
    /// the word plus one (release), and its waiters woken
    fn ring(&self, addr: u32);
}

/// A link in a renderer's memory, at `base`.
struct Remote {
    memory: Arc<dyn RendererMemory>,
    base: u32,
}

impl Shared for Remote {
    fn load(&self, k: usize) -> u32 {
        self.memory.load(self.base + 4 * k as u32)
    }
    fn store(&self, k: usize, v: u32) {
        self.memory.store(self.base + 4 * k as u32, v)
    }
    fn ring(&self, k: usize) {
        self.memory.ring(self.base + 4 * k as u32)
    }
    fn write(&self, at: usize, bytes: &[u8]) {
        self.memory.write(self.base + at as u32, bytes)
    }
    fn read(&self, at: usize, out: &mut [u8]) {
        self.memory.read(self.base + at as u32, out)
    }
}

enum Place {
    /// in the VM's memory: the link's memory is this device's (it lives as long as the device)
    Local(Local, #[allow(dead_code)] Box<[u64]>),
    Remote(Remote),
}

pub struct Link {
    place: Place,
}

impl Link {
    /// A link in the VM's memory (the OpenGL renderer runs inside it).
    pub fn local() -> Link {
        let mut memory = vec![0u64; tm_gpu_link::SIZE / 8].into_boxed_slice();
        // SAFETY: the boxed memory, aligned to 8, kept with the link
        let local = unsafe { Local::new(memory.as_mut_ptr() as *mut u8) };
        Link {
            place: Place::Local(local, memory),
        }
    }

    /// A link at `tm_gpu_link::VENUS_LINK_BASE` of a renderer's memory; its words start from nothing.
    pub fn remote(memory: Arc<dyn RendererMemory>) -> Link {
        let remote = Remote {
            memory,
            base: tm_gpu_link::VENUS_LINK_BASE,
        };
        remote.write(tm_gpu_link::WORDS, &[0; 4 * word::COUNT]);
        Link {
            place: Place::Remote(remote),
        }
    }

    fn shared(&self) -> &dyn SharedDyn {
        match &self.place {
            Place::Local(l, _) => l,
            Place::Remote(r) => r,
        }
    }

    /// Where the link is in the VM's memory, for the page to hand the renderer (a link in the VM's memory only).
    pub fn base(&self) -> Option<*const u8> {
        match &self.place {
            Place::Local(l, _) => Some(l.base() as *const u8),
            Place::Remote(_) => None,
        }
    }

    /// The renderer's state.
    pub fn state(&self) -> u32 {
        self.shared().load_dyn(word::STATE)
    }

    /// Put a command into the ring, with its fence if any. False: no room yet (the renderer has not caught up).
    pub fn push(&self, op: u32, fence: Option<Fence>, args: &[u32], bytes: &[u8]) -> bool {
        match &self.place {
            Place::Local(l, _) => tm_gpu_link::push(l, op, fence, args, bytes),
            Place::Remote(r) => tm_gpu_link::push(r, op, fence, args, bytes),
        }
    }

    /// Take the events the renderer posted, in order.
    pub fn events(&self, f: impl FnMut(Event)) {
        match &self.place {
            Place::Local(l, _) => tm_gpu_link::take_events(l, f),
            Place::Remote(r) => tm_gpu_link::take_events(r, f),
        }
    }

    /// Capability set `id`, once the renderer has filled its sets: its version and bytes. None: not filled yet, or
    /// the renderer has no such set.
    pub fn capset(&self, id: u32) -> Option<(u32, Vec<u8>)> {
        if self.state() != tm_gpu_link::READY {
            return None;
        }
        let mut out = vec![0u8; tm_gpu_link::CAPS_SIZE];
        let found = match &self.place {
            Place::Local(l, _) => tm_gpu_link::capset(l, id, &mut out),
            Place::Remote(r) => tm_gpu_link::capset(r, id, &mut out),
        };
        let (version, size) = found?;
        out.truncate(size);
        Some((version, out))
    }

    /// The largest record the ring takes (half of it: one always fits behind another).
    pub fn largest(&self) -> usize {
        tm_gpu_link::RING_SIZE / 2
    }

    /// Moves whenever the renderer has read a cursor image back.
    pub fn cursor_shape(&self) -> u32 {
        self.shared().load_dyn(word::CURSOR_SHAPE)
    }

    /// Where the cursor's image is (a link in the VM's memory only).
    pub fn cursor_image(&self) -> Option<*const u8> {
        // SAFETY: within the link
        self.base().map(|b| unsafe { b.add(tm_gpu_link::CURSOR) })
    }

    /// (for tests: the link as the renderer sees it)
    #[cfg(test)]
    pub fn test_local(&self) -> &Local {
        match &self.place {
            Place::Local(l, _) => l,
            Place::Remote(_) => panic!("a remote link"),
        }
    }
}

/// `Shared`'s loads, as a trait object (the ring operations take the concrete types).
trait SharedDyn {
    fn load_dyn(&self, k: usize) -> u32;
}

impl<T: Shared> SharedDyn for T {
    fn load_dyn(&self, k: usize) -> u32 {
        self.load(k)
    }
}
