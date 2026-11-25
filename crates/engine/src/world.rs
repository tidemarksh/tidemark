//! What the vCPUs of one engine share, whatever the instruction set: the arena in linear memory, the store of built
//! modules, the slots of units and how each was last translated (its recipe, so that every vCPU installs the same
//! bytes), and which physical pages hold translated code (writes to them are noted for every vCPU).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tm_engine_api::{Kick, KickReason, WriteObserver};

use crate::host;
use crate::layout::{ATTN_CHECK, ATTN_STOP, MAX_SLOTS};
use crate::shape::EntryTable;

/// What names a unit: where its entry is in physical memory, and the privilege level it runs at. (Not where it is
/// in linear memory: the same code is mapped at different addresses in different processes.)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub pa: u64,
    /// the privilege level (x86's CPL, AArch64's exception level)
    pub cpl: u8,
}

/// Writes made to guest RAM by others (devices, the reference meaning), noted until the dispatcher looks.
#[derive(Default)]
pub struct Written(
    pub Mutex<Vec<(u64, u64)>>,
    pub std::sync::atomic::AtomicBool,
);

impl WriteObserver for Written {
    fn written(&self, addr: u64, len: u64) {
        self.0.lock().unwrap().push((addr, len));
        self.1.store(true, Ordering::SeqCst);
    }
}

pub struct Stop(pub *const AtomicU32);
// SAFETY: the word is in the linear memory, which outlives every vCPU, and is only accessed atomically
unsafe impl Send for Stop {}
unsafe impl Sync for Stop {}

impl Kick for Stop {
    fn kick(&self, reason: KickReason) {
        let bit = match reason {
            KickReason::Stop => ATTN_STOP,
            KickReason::Interrupt => ATTN_CHECK,
        };
        // SAFETY: see `Stop`
        unsafe { &*self.0 }.fetch_or(bit, Ordering::SeqCst);
    }
    fn stop_word(&self) -> *const AtomicU32 {
        self.0
    }
}

/// A pointer to a vCPU's attention word (in the linear memory, which outlives every vCPU; only accessed atomically).
#[derive(Clone, Copy)]
pub struct Attn(pub *const AtomicU32);
unsafe impl Send for Attn {}
unsafe impl Sync for Attn {}

/// What the other vCPUs know of one vCPU.
pub struct Peer {
    pub written: Arc<Written>,
    pub attn: Attn,
    /// While the vCPU is inside translated code: the generation of code pages it has taken note of (it holds no
    /// remembered translation that lets it write a page marked before that generation). `u64::MAX` otherwise.
    pub seen: Arc<AtomicU64>,
}

/// What the vCPUs of one engine share.
pub struct World<O> {
    pub space: Arc<dyn host::Space>,
    /// the next free offset of the arena
    pub next: Mutex<u64>,
    /// the store of built modules: the next free offset, and the freed places by their size
    pub store: Mutex<(u64, HashMap<u64, Vec<u64>>)>,
    /// bytes of the arena given to the vCPUs' blocks and to tables of entries
    pub arena_used: [AtomicU64; 2],
    /// per physical page: some vCPU has translated code from it
    pub code: Vec<AtomicU8>,
    /// counts the pages marked in `code`, and the pages in the order they were marked
    pub generation: AtomicU64,
    pub code_log: Mutex<Vec<u64>>,
    pub peers: Mutex<Vec<Peer>>,
    /// The slot of every unit, and the linear address its entry had when the slot was made: the same for all vCPUs,
    /// so that the code of a unit (which calls other units by slot) is the same for all.
    pub slots: Mutex<HashMap<Key, (u32, u64)>>,
    /// the vector and floating-point operations translated code refers to by index
    pub ops: std::sync::RwLock<Vec<O>>,
    /// How each unit was last translated, by slot: a vCPU that needs the unit translates it the same way, and gets
    /// the same bytes, which the host then compiles only once.
    pub recipes: Mutex<HashMap<u32, Arc<Recipe>>>,
    /// by slot: how many recipes the unit has had. A vCPU whose translation is of an older recipe translates the
    /// unit again when it next comes to it, so that all vCPUs come to hold the same code.
    pub versions: Vec<AtomicU32>,
}

impl Drop for Recipe {
    fn drop(&mut self) {
        // (nobody can install it any more: its room in the store is free)
        if let Some(w) = self.world.upgrade() {
            w.store_free(self.wasm.0, self.wasm.1);
        }
    }
}

/// What a recipe frees when it goes: its room in the store of built modules.
pub trait StoreFree: Send + Sync {
    fn store_free(&self, at: u64, len: u64);
}

/// What, besides the guest's code itself, decides the bytes of a unit.
pub struct Recipe {
    /// which recipe of the unit this is (`World::versions`)
    pub version: u32,
    /// entries learned at run time (targets of indirect jumps, hot addresses inside the function), in order
    pub more: Vec<u64>,
    /// the unit's entries, in order
    pub entries: Vec<u64>,
    /// the table of entries by address, if the unit has indirect jumps: its shape and its cells
    pub table: Option<(EntryTable, Vec<(u32, u32)>)>,
    /// What was built from it, for the vCPUs that follow: the module (where it is in the store, its length), the
    /// extent of the code, the pages it is on (page as translated, physical page, first byte of code on it, one
    /// past the last), the slots it calls.
    pub wasm: (u64, u64),
    pub world: std::sync::Weak<dyn StoreFree>,
    pub lo: u64,
    pub hi: u64,
    pub pages: Vec<(u64, u64, u16, u16)>,
    pub insns: u32,
    pub callees: Vec<u32>,
}

impl<O: Copy + PartialEq> World<O> {
    /// Zeroed bytes in the linear memory: their offset.
    pub fn alloc(&self, bytes: u64, align: u64) -> u64 {
        let mut next = self.next.lock().unwrap();
        let at = next.next_multiple_of(align);
        assert!(
            at + bytes <= self.space.arena().1,
            "the engine's arena is full: {} bytes asked for; blocks {} MB, tables of entries {} MB of {} MB",
            bytes,
            self.arena_used[0].load(Ordering::SeqCst) >> 20,
            self.arena_used[1].load(Ordering::SeqCst) >> 20,
            (self.space.arena().1 - self.space.arena().0) >> 20
        );
        *next = at + bytes;
        at
    }

    /// Room for a module of `len` bytes in the store (sizes are rounded up, so that freed room is found again).
    pub fn store_room(len: u64) -> u64 {
        if len <= 1 << 16 {
            len.next_power_of_two().max(256)
        } else {
            len.next_multiple_of(1 << 16)
        }
    }
    pub fn store_alloc(&self, len: u64) -> u64 {
        let room = Self::store_room(len);
        let mut store = self.store.lock().unwrap();
        if let Some(at) = store.1.get_mut(&room).and_then(|v| v.pop()) {
            return at;
        }
        // (a module lies inside one piece)
        let mut at = store.0;
        if at / host::STORE_PIECE != (at + room - 1) / host::STORE_PIECE {
            at = at.next_multiple_of(host::STORE_PIECE);
        }
        assert!(
            at + room <= self.space.store_bytes(),
            "the store of built modules is full ({} MB)",
            self.space.store_bytes() >> 20
        );
        store.0 = at + room;
        at
    }
    pub fn store_free(&self, at: u64, len: u64) {
        self.store
            .lock()
            .unwrap()
            .1
            .entry(Self::store_room(len))
            .or_default()
            .push(at);
    }

    /// The slot of the unit with this key, and the address its code is translated at (`va`, if this makes the slot).
    pub fn slot_of(&self, key: Key, va: u64) -> (u32, u64) {
        let mut slots = self.slots.lock().unwrap();
        let next = slots.len() as u32;
        let s = *slots.entry(key).or_insert((next, va));
        assert!((s.0 as u64) < MAX_SLOTS, "more units than there are slots");
        s
    }

    /// The index of an operation in the list translated code refers to.
    pub fn op_index(&self, op: O) -> u32 {
        if let Some(k) = self.ops.read().unwrap().iter().position(|o| *o == op) {
            return k as u32;
        }
        let mut ops = self.ops.write().unwrap();
        match ops.iter().position(|o| *o == op) {
            Some(k) => k as u32,
            None => {
                ops.push(op);
                ops.len() as u32 - 1
            }
        }
    }

    pub fn is_code(&self, page: u64) -> bool {
        self.code
            .get((page >> 12) as usize)
            .is_some_and(|c| c.load(Ordering::SeqCst) != 0)
    }

    /// vCPU `me` is about to translate code on this page. From now on no vCPU writes the page without the others
    /// hearing of it: returns when every other vCPU has dropped what let it write the page directly.
    pub fn protect(&self, me: usize, page: u64) {
        let Some(c) = self.code.get((page >> 12) as usize) else {
            return;
        };
        if c.swap(1, Ordering::SeqCst) != 0 {
            return;
        }
        let g = {
            let mut log = self.code_log.lock().unwrap();
            log.push(page);
            self.generation.store(log.len() as u64, Ordering::SeqCst);
            log.len() as u64
        };
        let waiting: Vec<(Attn, Arc<AtomicU64>)> = self
            .peers
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(k, _)| *k != me)
            .map(|(_, p)| (p.attn, p.seen.clone()))
            .collect();
        for (attn, seen) in waiting {
            // (a vCPU inside translated code leaves it at its next attention check, and takes note on the way back in)
            while seen.load(Ordering::SeqCst) < g {
                unsafe { &*attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
                std::thread::yield_now();
            }
        }
    }

    /// Guest RAM was written (by vCPU `from`, or by a device): the vCPUs other than `from` look at their units.
    pub fn tell(&self, from: Option<usize>, addr: u64, len: u64) {
        // A write to pages that hold no code of any vCPU concerns nobody: a page is marked as holding code before
        // its bytes are read for translation, so what is written before the mark is what gets translated.
        let code = ((addr >> 12)..=((addr + len.max(1) - 1) >> 12)).any(|p| self.is_code(p << 12));
        if !code {
            return;
        }
        for (k, p) in self.peers.lock().unwrap().iter().enumerate() {
            if Some(k) == from {
                continue;
            }
            p.written.0.lock().unwrap().push((addr, len));
            p.written.1.store(true, Ordering::SeqCst);
            if code {
                unsafe { &*p.attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
            }
        }
    }
}

/// Writes that others than the engine make to guest RAM (devices, the boot loader).
pub struct Outside<O: Copy + PartialEq + Send + Sync + 'static>(pub Arc<World<O>>);

impl<O: Copy + PartialEq + Send + Sync + 'static> WriteObserver for Outside<O> {
    fn written(&self, addr: u64, len: u64) {
        self.0.tell(None, addr, len);
    }
}

impl<O: Copy + PartialEq + Send + Sync> StoreFree for World<O> {
    fn store_free(&self, at: u64, len: u64) {
        World::store_free(self, at, len)
    }
}
