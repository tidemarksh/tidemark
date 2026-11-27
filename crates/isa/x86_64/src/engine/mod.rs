//! An engine whose unit of translation is the activation of a guest function.
//!
//! One guest function (the code reachable from the target of a CALL, up to its returns) becomes one wasm function.
//! A guest CALL is a wasm call, a guest RET a wasm return. The general registers and the flags of the last
//! operation are wasm locals for the whole activation; they are written to the context block only at calls and
//! when the unit leaves. Whatever the unit does not translate (privileged instructions, floating point for now)
//! is run by the reference meaning (`crate::step`), as is code that has not run often enough to be
//! translated.
//!
//! This engine is `engine-fn` with another first stage (`warm.rs`): code that is not translated is run a straight
//! line at a time from remembered decodings, through the table of remembered translations.

pub mod emit;

pub mod blocks;
pub mod first;
pub mod interpreting;
pub mod rt;
pub mod unit;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::Platform as Machine;
use crate::WalkMem;
use crate::arch::ArchState;
use crate::arch::{Activity, rflags, seg};
use crate::effect::{Access, SysEffect};
use crate::flags::materialize;
use crate::paging::{self, PagingMode};
use crate::step::{Step, deliver_exception, deliver_interrupt, step};
use crate::sys::insn::is_sys_cached;
use host::{CodeHost, EXITED};
use iced_x86::Instruction;
use rt::{ATTN_CHECK, ATTN_STOP, Runtime, ctx};
pub use tm_engine::host;
use tm_engine_api::{Engine, Exit, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId, WriteObserver};

/// By default a unit is translated when its entry has been reached this many times. (Measured on the first Python
/// run, two runs each: 3 -> 40.2 / 40.4 s, 8 -> 41.4 / 40.6 s, 24 -> 42.7 / 42.4 s.)
pub const HOT: u32 = 64;
/// (2026-11-26) The heat (8 for an arrival by a call, 1 otherwise) from which another vCPU's recipe is taken
/// at an address this vCPU has no unit for (1: at the first arrival, as since 2026-11-23).
const TAKE_HEAT: u64 = 1;

/// Form S1: a unit is warm at this fraction of the arrivals that make it translated.
const WARM_DIV: u32 = 2;

/// How many arrivals at places that are not yet entries of a translated function are waited for before it is
/// translated again for the first time.
const FIRST_RETRANSLATION: u32 = 1;

/// Size of the dispatcher's table of recently found entries.
const RECENT: usize = 1 << 14;

/// A hasher for maps whose keys are addresses and small numbers: one multiplication per word. (The standard one is
/// made to resist chosen keys; the dispatcher looks up two such maps at every transfer of control it sees.)
#[derive(Default, Clone, Copy)]
pub struct Mix(u64);
impl std::hash::Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
}
type Fast<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Mix>>;

/// What names a unit: where its entry is in physical memory, and the privilege level it runs at. (Not where it is
/// in linear memory: the same code is mapped at different addresses in different processes.)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    pa: u64,
    cpl: u8,
}

struct UnitInfo {
    key: Key,
    /// the linear address of the entry when the unit was made: the unit's code is translated as if it were
    /// there, and runs wherever it is mapped (`ctx::DELTA`)
    orig: u64,
    /// offset of the verification word: the mapping epoch in which the unit was last verified (0: never, or dead)
    cell: u64,
    /// (linear page, physical page, first byte of code on the page, one past the last)
    pages: Vec<(u64, u64, u16, u16)>,
    translated: bool,
    /// extent of the code and the entries, as translated
    lo: u64,
    hi: u64,
    entries: Vec<u64>,
    /// targets of this unit's indirect jumps seen by the dispatcher that are inside it but were not entries
    jump_targets: Vec<u64>,
    /// such arrivals since the unit was last translated, and how many make it worth translating again
    misses: u32,
    retranslate_at: u32,
    /// jump targets learned since the unit was last translated
    fresh_targets: u32,
    /// the keys under which the unit's entries are registered
    entry_keys: Vec<Key>,
    /// guest instructions and bytes of wasm of the current translation
    insns: u32,
    wasm: u32,
    /// the recipe the translation was made from
    version: u32,
    /// this vCPU's table of entries by address: (offset, cells it has room for)
    table: (u64, u64),
}

/// Writes made to guest RAM by others (devices, the reference meaning), noted until the dispatcher looks.
#[derive(Default)]
struct Written(Mutex<Vec<(u64, u64)>>, std::sync::atomic::AtomicBool);

impl Written {
    /// Note a write. A processor that is halted does not look at its list; so that the list stays small however
    /// long that lasts, a list that has grown long is rewritten as the pages written, each once.
    fn note(&self, addr: u64, len: u64) {
        let mut list = self.0.lock().unwrap();
        list.push((addr, len));
        let n = list.len();
        if n >= 4096 && n.is_power_of_two() {
            let mut pages: Vec<(u64, u64)> = Vec::with_capacity(n);
            for &(a, l) in list.iter() {
                let mut p = a & !0xfff;
                while p < a + l.max(1) {
                    pages.push((p, 4096));
                    p += 4096;
                }
            }
            pages.sort_unstable();
            pages.dedup();
            *list = pages;
        }
        drop(list);
        self.1.store(true, Ordering::SeqCst);
    }
}

impl WriteObserver for Written {
    fn written(&self, addr: u64, len: u64) {
        self.note(addr, len);
    }
}

struct Stop(*const AtomicU32);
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

/// A word that one processor's thread writes at every entry into translated code and every return from it, and
/// that the others read: alone on its cache lines. (Measured with 16 processors: the stores to these words, which
/// lay side by side, were the hottest instructions of the dispatcher.)
#[repr(align(128))]
#[derive(Default)]
pub struct Apart(AtomicU64);
impl std::ops::Deref for Apart {
    type Target = AtomicU64;
    fn deref(&self) -> &AtomicU64 {
        &self.0
    }
}

/// Counts of what the engine did (for reports).
#[derive(Default, Clone, Debug)]
pub struct Stats {
    /// instructions run by the reference meaning
    pub interpreted: u64,
    /// entries into translated code from the dispatcher
    pub entries: u64,
    pub units: u64,
    pub wasm_bytes: u64,
    /// Form S1: modules built, their bytes, and units taken along by another's translation
    pub modules: u64,
    pub retranslated: u64,
    /// translations made the way another vCPU had made them (the same bytes: compiled once by the host)
    pub adopted: u64,
    /// why translated code came back to the dispatcher (indexed by `rt::why`)
    pub back: [u64; rt::why::COUNT],
    /// of the entries, how many were made on the dispatcher's short path (the next entry found without leaving the
    /// context block)
    pub chained: u64,
    /// turns of the dispatcher's loop, and times the remembered translations were all forgotten
    pub turns: u64,
}

/// A pointer to a vCPU's attention word (in the linear memory, which outlives every vCPU; only accessed atomically).
#[derive(Clone, Copy)]
struct Attn(*const AtomicU32);
unsafe impl Send for Attn {}
unsafe impl Sync for Attn {}

/// What the other vCPUs know of one vCPU.
struct Peer {
    written: Arc<Written>,
    attn: Attn,
    /// While the vCPU is inside translated code: the generation of code pages it has taken note of (it holds no
    /// remembered translation that lets it write a page marked before that generation). `u64::MAX` otherwise.
    seen: Arc<Apart>,
}

/// What the vCPUs of one engine share.
pub struct World {
    space: Arc<dyn host::Space>,
    /// Form S2: the block the thread that compiles ahead gives the units it calls: its attention word is set, so
    /// every unit returns at once
    compile_ctx: std::sync::OnceLock<u64>,
    /// Form E2: the glue's modules in the store: (slot, where, bytes)
    glue: Mutex<Vec<(u32, u64, u64)>>,
    /// the next free offset of the arena
    next: Mutex<u64>,
    /// the store of built modules: the next free offset, and the freed places by their size
    store: Mutex<(u64, HashMap<u64, Vec<u64>>)>,
    /// bytes of the arena given to the vCPUs' blocks and to tables of entries
    arena_used: [AtomicU64; 2],
    /// per physical page: some vCPU has translated code from it, or is translating code from it
    code: Vec<AtomicU32>,
    /// per physical page: how many hold it marked (a unit installed on a vCPU; a translation being made), under
    /// the lock: the mark goes when the last holder lets go, so that writes to a page that held code once are
    /// ordinary writes again. (Measured, Go at 16 processors, when marks were never taken back: 36 M writes per
    /// processor to marked pages, each told to all processors.)
    /// per page that holds code: how many marks each vCPU holds on it (its units with code there, its translations
    /// under way). (2026-11-24: by vCPU, so that a write to the page is told to the holders only.)
    holders: Mutex<HashMap<u64, Vec<u32>>>,
    /// counts the pages marked in `code`, and the pages in the order they were marked
    generation: AtomicU64,
    code_log: Mutex<Vec<u64>>,
    peers: Mutex<Vec<Peer>>,
    /// The slot of every unit, and the linear address its entry had when the slot was made: the same for all vCPUs,
    /// so that the code of a unit (which calls other units by slot) is the same for all.
    slots: Mutex<HashMap<Key, (u32, u64)>>,
    /// the vector and floating-point operations translated code refers to by index
    pub ops: std::sync::RwLock<Vec<rt::Op>>,
    /// How each unit was last translated, by slot: a vCPU that needs the unit translates it the same way, and gets
    /// the same bytes, which the host then compiles only once.
    recipes: Mutex<HashMap<u32, Arc<Recipe>>>,
    /// (2026-11-23) Where the entries of the recipes are (physical address and privilege level): the slot of the
    /// unit. A vCPU that arrives at such an address for the first time takes the recipe at once, instead of
    /// running the code in the first stage until it has itself arrived there as often as translating takes.
    /// (Measured, Rust at 8 processors: 10% of the processors' time was in the first stage.) An entry here may be
    /// of a recipe that is gone: it is only where to look.
    entry_slots: std::sync::RwLock<HashMap<Key, u32>>,
    /// by slot: what names the unit, and the linear address its code was first seen at
    slot_info: Mutex<Vec<(Key, u64)>>,
    /// by slot: how many recipes the unit has had. A vCPU whose translation is of an older recipe translates the
    /// unit again when it next comes to it, so that all vCPUs come to hold the same code.
    versions: Vec<AtomicU32>,
    /// Form U1: translations asked of the thread that translates, and what it made (for the vCPU that asked);
    /// whether that thread runs; the functions known to be functions (as `WarmVcpu::known_fn`, for that thread)
    jobs: Mutex<std::collections::VecDeque<Job>>,
    jobs_cv: std::sync::Condvar,
    done: Mutex<Vec<DoneJob>>,
    done_n: AtomicU32,
    offthread: std::sync::atomic::AtomicBool,
    known: Mutex<std::collections::BTreeSet<(u8, u64)>>,
}

/// Form U1: a unit to translate: its slot, key, original entry, where its code is now, the entries learned.
struct Item {
    slot: u32,
    key: Key,
    orig: u64,
    delta: u64,
    more: Vec<u64>,
}

/// Form U1: units to translate into one module, with what the translation reads: the vCPU's state as it was
/// when asked (its paging mode), the RAM, the block written into the code, the table's base.
struct Job {
    me: usize,
    items: Vec<Item>,
    st: ArchState,
    mem: PhysMem,
    cbase: u64,
    tbase: u32,
}

/// Form U1: what the thread that translates made of a job: the module (handed to the threads that compile
/// ahead, or not: its word is then set already), its units, each unit's entries as learned, the units that could not
/// be translated (true: too large), the functions found, counts.
struct DoneJob {
    me: usize,
    flag: u64,
    at: u64,
    len: u64,
    handed: bool,
    units: Vec<(u32, Arc<Recipe>, u64)>,
    more: Vec<(u32, Vec<u64>)>,
    failed: Vec<(u32, bool)>,
    known: Vec<(u8, u64)>,
    guest_insns: u64,
    slots: Vec<u32>,
}

/// Form S1: a built module in the store (the functions of one or more units), held by the recipes of its units.
struct Stored {
    world: std::sync::Weak<World>,
    at: u64,
    len: u64,
}

impl Drop for Stored {
    fn drop(&mut self) {
        // (nobody can install it any more: its room in the store is free)
        if let Some(w) = self.world.upgrade() {
            w.store_free(self.at, self.len);
        }
    }
}

/// The marks a translation holds on the pages it reads, until the unit is installed (the unit then holds its own).
struct Held(Arc<World>, Vec<u64>, usize);
impl Drop for Held {
    fn drop(&mut self) {
        for &page in &self.1 {
            self.0.release(self.2, page);
        }
    }
}

/// Form S1: a unit translated but not yet in a module.
struct Prepared {
    slot: u32,
    delta: u64,
    out: emit::Emitted,
    entries: Vec<u64>,
    table: Option<(emit::EntryTable, Vec<(u32, u32)>)>,
    lo: u64,
    hi: u64,
    insns: u32,
    pages: Vec<(u64, u64, u16, u16)>,
    callees: Vec<u32>,
    /// form A1: the block written into the code as a constant (0: none)
    cbase: u64,
    /// the bytes of the code (and jump tables) on each of `pages`, as the translation read them (a translation made
    /// by the vCPU itself; the thread that translates hands its copy over separately)
    code: Vec<Vec<u8>>,
    _held: Held,
}

/// Form S2: a module handed to the thread that compiles ahead, not installed yet: the word that thread sets,
/// where the module is, the count of first-stage instructions when it was handed over, and its units (slot, recipe,
/// where the code was mapped).
struct PendingModule {
    flag: u64,
    at: u64,
    len: u64,
    units: Vec<(u32, Arc<Recipe>, u64)>,
}

enum Built {
    /// nothing to put into a module: the unit was taken from another vCPU's recipe (true), or cannot be translated
    Done(bool),
    Fn(Box<Prepared>),
}

/// What, besides the guest's code itself, decides the bytes of a unit.
struct Recipe {
    /// which recipe of the unit this is (`World::versions`)
    version: u32,
    /// entries learned at run time (targets of indirect jumps, hot addresses inside the function), in order
    more: Vec<u64>,
    /// the unit's entries, in order
    entries: Vec<u64>,
    /// the table of entries by address, if the unit has indirect jumps: its shape and its cells
    table: Option<(emit::EntryTable, Vec<(u32, u32)>)>,
    /// What was built from it, for the vCPUs that follow: the module (where it is in the store, its length), the
    /// extent of the code, the pages it is on (page as translated, physical page, first byte of code on it, one
    /// past the last), the slots it calls.
    /// (form S1: the module holds the functions of several units; this unit's is `f<index>`, of `size` bytes)
    module: Arc<Stored>,
    index: u32,
    size: u64,
    lo: u64,
    hi: u64,
    pages: Vec<(u64, u64, u16, u16)>,
    insns: u32,
    callees: Vec<u32>,
    /// form A1: the vCPU's block written into the code as a constant (0: reached through the global, the same for
    /// every vCPU): a recipe with one is taken only by the vCPU whose block it is
    cbase: u64,
    /// the bytes of code on each page (in the order of `pages`) that the unit was translated from: a vCPU that
    /// takes the recipe looks whether they are still there (no page is kept marked for a recipe alone)
    code: Vec<Vec<u8>>,
}

impl World {
    fn compile_ctx(&self) -> u64 {
        *self.compile_ctx.get_or_init(|| {
            let at = self.alloc(rt::BLOCK_BYTES, 4096);
            // SAFETY: a word of the block just allocated, in the linear memory
            unsafe { *(self.space.base().wrapping_add((at + ctx::ATTN) as usize) as *mut u32) = 1 };
            at
        })
    }

    /// The entries of a recipe just made for the unit of `slot` (code at privilege level `cpl`).
    fn note_entries(&self, slot: u32, cpl: u8, entries: &[u64], pages: &[(u64, u64, u16, u16)]) {
        let mut map = self.entry_slots.write().unwrap();
        for &e in entries {
            if let Some(p) = pages.iter().find(|p| p.0 == e & !0xfff) {
                map.insert(
                    Key {
                        pa: p.1 | (e & 0xfff),
                        cpl,
                    },
                    slot,
                );
            }
        }
    }

    fn alloc(&self, bytes: u64, align: u64) -> u64 {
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
    fn store_room(len: u64) -> u64 {
        if len <= 1 << 16 {
            len.next_power_of_two().max(256)
        } else {
            len.next_multiple_of(1 << 16)
        }
    }
    fn store_alloc(&self, len: u64) -> u64 {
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
    fn store_free(&self, at: u64, len: u64) {
        self.space.store_freed(at);
        self.store
            .lock()
            .unwrap()
            .1
            .entry(Self::store_room(len))
            .or_default()
            .push(at);
    }

    /// The slot of the unit with this key, and the address its code is translated at (`va`, if this makes the slot).
    fn slot_of(&self, key: Key, va: u64) -> (u32, u64) {
        let mut slots = self.slots.lock().unwrap();
        let next = slots.len() as u32;
        let s = *slots.entry(key).or_insert((next, va));
        assert!(
            (s.0 as u64) < rt::GLUE_BASE,
            "more units than there are slots"
        );
        if s.0 == next {
            self.slot_info.lock().unwrap().push((key, va));
        }
        s
    }

    /// The index of an operation in the list translated code refers to.
    fn op_index(&self, op: rt::Op) -> u32 {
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
    fn protect(&self, me: usize, page: u64) {
        let Some(c) = self.code.get((page >> 12) as usize) else {
            return;
        };
        // (2026-11-23) The mark and the entry in the log are made in one step, and a caller that finds the page
        // marked waits as well: for the generation there is now, which is the page's or a later one. Before, such
        // a caller returned at once, also while the one that had marked the page was still waiting: it then read
        // the page's bytes while another vCPU could still write them without anyone hearing of it.
        let g = {
            let mut holders = self.holders.lock().unwrap();
            let by = holders.entry(page).or_default();
            if by.len() <= me {
                by.resize(me + 1, 0);
            }
            by[me] += 1;
            // (2026-11-24) The page's word holds the generation it was marked in, and a caller that finds the page
            // marked waits for that generation. It waited for the newest one, whatever page that was for: counted,
            // Go at 16 processors, the waiting loops asked for attention 172 M times in a run.
            let was = c.load(Ordering::SeqCst);
            if was != 0 {
                was as u64
            } else {
                let mut log = self.code_log.lock().unwrap();
                let g = log.len() as u64 + 1;
                // (the page is marked before the generation is made known: nobody is granted a direct write to it
                // from here on)
                c.store(g as u32, Ordering::SeqCst);
                log.push(page);
                self.generation.store(g, Ordering::SeqCst);
                g
            }
        };
        let waiting: Vec<(usize, Attn, Arc<Apart>)> = self
            .peers
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(k, _)| *k != me)
            .map(|(k, p)| (k, p.attn, p.seen.clone()))
            .collect();
        for (k, attn, seen) in waiting {
            // (a vCPU inside translated code leaves it at its next attention check, and takes note on the way back in)
            let mut turns = 0u64;
            while seen.load(Ordering::SeqCst) < g {
                // (asked again now and then: the vCPU may have taken the request just before the generation moved.
                // 2026-11-24: it was asked at every turn of this loop, 172 M times in a Go run at 16 processors:
                // each time the line of the other vCPU's context block was taken from it.)
                if turns & 0xffff == 0 {
                    unsafe { &*attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
                }
                std::hint::spin_loop();
                turns += 1;
                // (2026-11-23: 2^31 turns were 10 to 40 s. A thread can be held that long by the host: with V8 writing
                // its map of generated code for perf, eight processors, a processor in the first stage was held, or blocked:
                // which is not known yet. 2^33, and where each processor is in the first stage.)
                if turns == 1 << 33 {
                    panic!(
                        "processor {me} has waited for processor {k} to take note of generation {g} without end"
                    );
                }
            }
        }
    }

    /// vCPU `me`, a holder of the mark of `page` (see `protect`), lets go.
    fn release(&self, me: usize, page: u64) {
        let Some(c) = self.code.get((page >> 12) as usize) else {
            return;
        };
        let mut holders = self.holders.lock().unwrap();
        if let Some(by) = holders.get_mut(&page) {
            if let Some(n) = by.get_mut(me) {
                *n = n.saturating_sub(1);
            }
            if by.iter().all(|n| *n == 0) {
                holders.remove(&page);
                c.store(0, Ordering::SeqCst);
            }
        }
    }

    /// Guest RAM was written (by vCPU `from`, or by a device): the vCPUs other than `from` look at their units.
    fn tell(&self, from: Option<usize>, addr: u64, len: u64) {
        // A write to pages that hold no code of any vCPU concerns nobody: a page is marked as holding code before
        // its bytes are read for translation, so what is written before the mark is what gets translated.
        let code = ((addr >> 12)..=((addr + len.max(1) - 1) >> 12)).any(|p| self.is_code(p << 12));
        if !code {
            return;
        }
        // (2026-11-24) Only the vCPUs that hold a mark on a written page are told: the others have no unit with code
        // there (a unit holds its pages from before its bytes are compared with memory, and what is written before
        // a mark is taken is what the holder then reads). Every vCPU was told, and asked for attention, at every
        // write: counted, Go at 16 processors, 40.6 M requests in a run (pages of code that the guest's kernel
        // gives to something else stay marked while a halted vCPU still has units there, and every write to them
        // came this way).
        let mut told: Vec<bool> = Vec::new();
        {
            let holders = self.holders.lock().unwrap();
            for page in (addr >> 12)..=((addr + len.max(1) - 1) >> 12) {
                if let Some(by) = holders.get(&(page << 12)) {
                    if told.len() < by.len() {
                        told.resize(by.len(), false);
                    }
                    for (k, n) in by.iter().enumerate() {
                        told[k] |= *n != 0;
                    }
                }
            }
        }
        if !told.iter().enumerate().any(|(k, t)| *t && Some(k) != from) {
            return;
        }
        for (k, p) in self.peers.lock().unwrap().iter().enumerate() {
            if Some(k) == from || !told.get(k).copied().unwrap_or(false) {
                continue;
            }
            p.written.note(addr, len);
            unsafe { &*p.attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
        }
    }
}

/// Writes that others than the engine make to guest RAM (devices, the boot loader).
struct Outside(Arc<World>);

impl WriteObserver for Outside {
    fn written(&self, addr: u64, len: u64) {
        self.0.tell(None, addr, len);
    }
}

pub struct WarmEngine {
    world: std::sync::OnceLock<Arc<World>>,
    /// makes the space once the size of the RAM is known
    make_space: Mutex<Option<Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>>>,
    hot: u32,
    /// how many processors the machine has (0: not told). What is kept for each processor is sized by it: with 16,
    /// the first stage's caches at their full size took 1.2 GiB of the VM's 1.4 GiB of heap, and the VM ran out
    /// of memory while the guest booted (2026-11-23).
    cpus: std::sync::atomic::AtomicUsize,
}

impl WarmEngine {
    /// Tell the engine how many processors the machine has (before the first is made).
    pub fn set_cpus(&self, cpus: usize) {
        self.cpus.store(cpus, Ordering::Relaxed);
    }

    /// `make_space(ram_bytes)` creates the linear memory (with room for the RAM and the engine's data). A unit is
    /// translated when its entry has been reached `hot` times.
    /// Form U1: translate what the vCPUs ask, on the calling thread, for ever (a thread of its own).
    pub fn serve(&self) {
        let Some(world) = self.world.get().cloned() else {
            return;
        };
        let mut host = world.space.code_host();
        world.offthread.store(true, Ordering::SeqCst);
        loop {
            let job = {
                let mut q = world.jobs.lock().unwrap();
                loop {
                    if let Some(j) = q.pop_front() {
                        break j;
                    }
                    q = world.jobs_cv.wait(q).unwrap();
                }
            };
            let done = run_job(&world, &mut *host, job);
            world.done.lock().unwrap().push(done);
            world.done_n.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn new(
        make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>,
        hot: u32,
    ) -> WarmEngine {
        WarmEngine {
            world: Default::default(),
            make_space: Mutex::new(Some(make_space)),
            hot: hot.max(1),
            cpus: Default::default(),
        }
    }
}

impl tm_engine::translator::Translator for WarmEngine {
    const HOT: u32 = HOT;
    fn make(make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>, hot: u32) -> Self {
        WarmEngine::new(make_space, hot)
    }
    fn runtime() -> Vec<host::RtFn> {
        rt::runtime()
    }
    fn steps(v: &WarmVcpu) -> u64 {
        v.stats.interpreted
    }
    fn report(v: &WarmVcpu) -> String {
        v.report()
    }
    fn set_cpus(&self, cpus: usize) {
        WarmEngine::set_cpus(self, cpus)
    }
    fn serve(&self) {
        WarmEngine::serve(self)
    }
}

impl Engine for WarmEngine {
    type Isa = crate::X86_64;
    type Vcpu = WarmVcpu;

    fn name(&self) -> &'static str {
        "warm"
    }

    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem {
        let make = self
            .make_space
            .lock()
            .unwrap()
            .take()
            .expect("new_ram is called once");
        let space = make(bytes);
        let top = regions.iter().map(|r| r.guest + r.len).max().unwrap_or(0);
        let world = Arc::new(World {
            next: Mutex::new(space.arena().0),
            store: Mutex::new((0, HashMap::new())),
            arena_used: Default::default(),
            code: (0..top.div_ceil(4096)).map(|_| AtomicU32::new(0)).collect(),
            generation: AtomicU64::new(0),
            code_log: Mutex::new(Vec::new()),
            peers: Mutex::new(Vec::new()),
            slots: Mutex::new(HashMap::new()),
            ops: Default::default(),
            recipes: Mutex::new(HashMap::new()),
            entry_slots: Default::default(),
            slot_info: Default::default(),
            versions: (0..rt::MAX_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            holders: Default::default(),
            glue: Default::default(),
            compile_ctx: Default::default(),
            space,
            jobs: Default::default(),
            jobs_cv: Default::default(),
            done: Default::default(),
            done_n: Default::default(),
            offthread: Default::default(),
            known: Default::default(),
        });
        let observer = Some(Arc::new(Outside(world.clone())) as Arc<dyn WriteObserver>);
        let at = world.space.ram_at();
        // SAFETY: the space's guest memory has `bytes` at `ram_at`, lives as long as the engine, and is only reached
        // through raw pointers and atomics
        #[cfg(not(target_family = "wasm"))]
        let mem = unsafe {
            PhysMem::from_raw(
                world.space.guest_base().wrapping_add(at as usize),
                at,
                bytes,
                regions,
                observer,
            )
        };
        #[cfg(target_family = "wasm")]
        let mem = PhysMem::in_guest_memory(at, bytes, regions, observer);
        assert!(self.world.set(world).is_ok());
        mem
    }

    /// (To be called on the thread that will run the vCPU: the code host belongs to the thread.)
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: ArchState) -> WarmVcpu {
        let (map_seen, placements_seen) = (mem.generation(), mem.placements());
        let world = self.world.get().expect("new_ram comes first").clone();
        let mut host = world.space.code_host();
        // this vCPU's block: context, tables, verification words (rt::BLOCK_BYTES)
        let ctx_at = world.alloc(rt::BLOCK_BYTES, 4096);
        world.arena_used[0].fetch_add(rt::BLOCK_BYTES, Ordering::SeqCst);
        host.set_base(ctx_at as u32);
        // Form E2: the glue goes into every vCPU's table
        {
            let mut glue = world.glue.lock().unwrap();
            if glue.is_empty() {
                for (slot, wasm) in emit::glue_modules(world.space.shared_memory()) {
                    let at = world.store_alloc(wasm.len() as u64);
                    world.space.store_put(at, &wasm);
                    glue.push((slot, at, wasm.len() as u64));
                }
            }
            for &(slot, at, len) in glue.iter() {
                if let Err(e) = host.install(slot, at, len) {
                    panic!("the glue of slot {slot} was not accepted: {e}");
                }
            }
        }
        let (tlb_at, calls_at) = (ctx_at + rt::TLB_OFF, ctx_at + rt::CALLS_OFF);
        let base = world.space.base();
        let written: Arc<Written> = Arc::default();
        let seen = Arc::new(Apart(AtomicU64::new(u64::MAX)));
        let me = {
            let mut peers = world.peers.lock().unwrap();
            peers.push(Peer {
                written: written.clone(),
                attn: Attn(base.wrapping_add((ctx_at + ctx::ATTN) as usize) as *const AtomicU32),
                seen: seen.clone(),
            });
            peers.len() - 1
        };
        let rt = Box::new(Runtime {
            mem,
            world: world.clone(),
            me,
            base,
            ctx: ctx_at,
            st: state,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Machine,
            pending: None,
            code_pages: HashMap::new(),
            by_pa: HashMap::new(),
            dirty_units: Vec::new(),
            op_counts: Vec::new(),
            miss_cross: 0,
            miss_conflict: 0,
            miss_upgrade: 0,
            tlb: [tlb_at, tlb_at + rt::TLB_BYTES],
            calls: [calls_at, calls_at + rt::CALLS_BYTES],
            tbase: host.table_base(),
            tlb_mode: None,
            tlb_used: [Vec::new(), Vec::new()],
            tlb_used_global: [Vec::new(), Vec::new()],
            tlb_wrote: [
                vec![0u64; world.code.len().div_ceil(64)],
                vec![0u64; world.code.len().div_ceil(64)],
            ],
            last_leaf: None,
            tlb_2m: [false; 2],
            tlb_1g: [Vec::new(), Vec::new()],
        });
        unsafe {
            *rt.ctx32(ctx::EPOCH) = 1;
            *rt.ctx32(ctx::EPOCH_K) = 1;
        }
        let mut rt = rt;
        rt.tlb_init();
        // (2026-11-24, tried and taken back) Arrivals are counted by each vCPU for itself: with N vCPUs a place is
        // translated after up to N times the arrivals meant, and two thirds of the instructions the first stage runs
        // (Rust at 8 processors 2.5 G, Node at 4 1.4 G) are at places whose arrivals are still being counted. Asking
        // each vCPU for 64 / N arrivals (least 4) cut those instructions (Rust -41%, Go -70%) and doubled what is
        // translated (Rust 1.0 -> 1.7 GB of wasm, Node 2.5 -> 5.2 GB): the host's optimizing compiler was busy 94% of
        // the time instead of 82%, and the runs took longer (Rust 189.5/107.2 -> 234.3/113.6 s, Node 197.7/167.3 ->
        // 256.8/196.7 s, Go 235.9/260.2 -> 252.9/255.6 s). What a translation costs the host decides the threshold.
        let hot = self.hot;
        WarmVcpu {
            map_seen,
            placements_seen,
            id,
            hot,
            host,
            world,
            me,
            written,
            seen,
            taken_note: 0,
            rt,
            units: Vec::new(),
            by_key: HashMap::new(),
            known_fn: Default::default(),
            entry_of: Fast::default(),
            heat: Fast::default(),
            effects: Vec::new(),
            at_call: false,
            straight: false,
            written_spare: Vec::new(),
            by_jump: false,
            no_heat: false,
            recent: vec![(1, 0, 0, 0, 0, 0, 0); RECENT],
            warm: first::Warm::new(),
            interp: blocks::Interp::new({
                // (up to 8 processors: the full size each, as measured so far. Above: 128 MiB for all together,
                // 72 bytes an instruction. With 16 at half the full size each, 576 MiB, Go's build still ran the
                // VM out of its 1.4 GiB of heap after 92 s.)
                let n = self.cpus.load(Ordering::Relaxed);
                if n <= 8 {
                    blocks::MAX_OPS
                } else {
                    (128 << 20) / 72 / n
                }
            }),
            interrupts: 0,
            code_at: [vec![0; 1024], vec![0; 1024]],
            code_at_2m: [vec![0; 1024], vec![0; 1024]],
            code_on_1g: [false; 2],
            kernel_nonglobal: Vec::new(),
            xl_count: 1,
            heat_weight: 1,
            too_big: Default::default(),
            warm_q: Vec::new(),
            pending: Vec::new(),
            inflight: Default::default(),
            replacing: Default::default(),
            stats: Stats::default(),
        }
    }
}

/// (only to give a null machine pointer a type)
struct NoMachine;
impl crate::Platform for NoMachine {
    fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _: u64, _: u32, _: u64) {}
    fn io_in(&mut self, _: u16, _: u32) -> u32 {
        0
    }
    fn io_out(&mut self, _: u16, _: u32, _: u32) {}
    fn tsc(&mut self) -> u64 {
        0
    }
    fn msr_read(&mut self, _: u32) -> Option<u64> {
        None
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Option<()> {
        None
    }
    fn cr8_read(&mut self) -> u64 {
        0
    }
    fn cr8_write(&mut self, _: u64) {}
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        [0; 4]
    }
    fn random(&mut self) -> u64 {
        0
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        None
    }
    fn acknowledge_interrupt(&mut self, _: u8) {}
}

pub struct WarmVcpu {
    /// the guest-physical map's generation and the count of placements last seen (`PhysMem`)
    map_seen: u64,
    placements_seen: u64,
    id: VcpuId,
    hot: u32,
    /// compiles and calls this vCPU's translated code (it belongs to the vCPU's thread)
    host: Box<dyn CodeHost>,
    world: Arc<World>,
    me: usize,
    /// writes to guest RAM by others, until the dispatcher looks
    written: Arc<Written>,
    seen: Arc<Apart>,
    /// the generation of code pages at which the remembered translations were last forgotten
    taken_note: u64,
    rt: Box<Runtime>,
    /// by slot
    /// (a pointer a slot: slots are the machine's, and a vCPU knows only the units it has met. As units in the
    /// list, 152 bytes a slot for every vCPU, the list was 11 MB a vCPU with 16 of them after four minutes of Go's
    /// build, and the VM ran out of memory when one grew, 2026-11-23)
    units: Vec<Option<Box<UnitInfo>>>,
    /// the unit of a function, by the key of its entry
    by_key: HashMap<Key, u32>,
    /// (privilege level, linear address) of what is known to be a function entry: the target of a call
    known_fn: std::collections::BTreeSet<(u8, u64)>,
    /// where translated code can be entered: (slot, entry index), by the key of the address
    entry_of: Fast<Key, (u32, u32)>,
    heat: Fast<Key, u32>,
    effects: Vec<SysEffect>,
    /// RIP is the target of a call (or the start of a handler): the entry of a function
    at_call: bool,
    /// the reference has just run an instruction that goes on to the next one: RIP is not the target of anything,
    /// so it is neither looked up among the entries nor counted
    straight: bool,
    written_spare: Vec<(u64, u64)>,
    /// ... and it is the target of a jump out of a function, not of a call
    by_jump: bool,
    /// the reference is running code inside a translated function, from a jump target just learned
    no_heat: bool,
    /// entries found recently, by linear address: (address, privilege level, slot, entry index, verification word,
    /// the unit's translation count when found: the entry indices are those of that translation)
    recent: Vec<(u64, u8, u32, u32, u64, u32, u64)>,
    /// the first stage's memory of decodings
    warm: first::Warm,
    /// Form C1: the first stage as an interpreter of decoded instructions
    interp: blocks::Interp,
    /// interrupts delivered
    interrupts: u64,
    /// By kind of unit (user, kernel): the linear pages the units valid in the current epoch depend on, as a set of
    /// 65,536 bits by a hash of the page's number (a page may be taken to be in the set when it is not).
    code_at: [Vec<u64>; 2],
    /// The same for the 2 MiB regions (address >> 21) of the pages of valid units that a 2 MiB mapping maps (INVLPG
    /// of any address of such a mapping ends the translation of all of it); and whether a valid unit has a page
    /// that a 1 GiB mapping maps, or whose mapping could not be looked at (then any INVLPG moves the epoch).
    code_at_2m: [Vec<u64>; 2],
    code_on_1g: [bool; 2],
    /// The kernel units valid now that have code on a page that is not global (by slot): a write of CR3 makes them
    /// be verified again, one by one. (2026-11-23, first cut: one flag for all kernel units, set for good. It was
    /// set in every run: the page tables the kernel boots with are not global.)
    kernel_nonglobal: Vec<u32>,
    /// how often the entries of translated units have changed
    xl_count: u32,
    /// what the next arrival counted by the dispatcher stands for (arrivals the first stage did not report)
    heat_weight: u32,
    /// units whose translation was too large for the host to compile
    too_big: std::collections::HashSet<u32>,
    /// Form S1: units that have become warm (key, where seen), newest last
    warm_q: Vec<(Key, u64)>,
    /// Form S2: modules handed to the thread that compiles ahead
    pending: Vec<PendingModule>,
    /// Form U1: slots asked of the thread that translates, not reported yet
    inflight: std::collections::HashSet<u32>,
    /// Form U2: slots translated again on that thread, whose present translation runs until the new one is
    /// installed
    replacing: std::collections::HashSet<u32>,
    pub stats: Stats,
}

/// Instructions a unit does not translate: the reference runs them, one at a time.
/// Whether the reference runs the instruction for translated code (a unit ends its block at it).
pub fn is_terminal(i: &Instruction) -> bool {
    // (form I: cli and sti are translated; in user code, and where an interrupt waits, the unit still leaves them
    // to the reference)
    // (2026-11-24: swapgs too, in kernel code. Counted, Go at 16 processors: of 81 M instructions the reference ran
    // for translated code, 24.6 M were swapgs: one on the way into the kernel and one on the way out, each a turn of
    // the dispatcher with the instruction decoded and stepped.)
    is_sys_cached(i)
        && !matches!(
            i.mnemonic(),
            iced_x86::Mnemonic::Cli
                | iced_x86::Mnemonic::Sti
                | iced_x86::Mnemonic::Rdtsc
                | iced_x86::Mnemonic::Rdtscp
                | iced_x86::Mnemonic::Swapgs
        )
        && !emit::reads_sel_or_cr2(i)
}

impl WarmVcpu {
    /// The guest's memory, without counting one more holder of it. (The count is one word that every vCPU's thread
    /// would write on every turn of its dispatcher: measured with 16 vCPUs, about half of the dispatcher's time.)
    fn mem<'a>(&self) -> &'a PhysMem {
        // SAFETY: the runtime (boxed, never moved) holds the memory for as long as the vCPU exists, and nothing
        // replaces it; the reference is used within one turn of the dispatcher
        unsafe { &*(&self.rt.mem as *const PhysMem) }
    }
    /// The mapping epoch the units of code at privilege level `cpl` are verified in.
    fn epoch_of(&self, cpl: u8) -> u32 {
        unsafe {
            *self
                .rt
                .ctx32(if cpl == 3 { ctx::EPOCH } else { ctx::EPOCH_K })
        }
    }
    /// Every unit of user code (or, `kernel`, of kernel code) is to be verified again before it next runs.
    fn move_epoch(&mut self, kernel: bool) {
        unsafe {
            *self
                .rt
                .ctx32(if kernel { ctx::EPOCH_K } else { ctx::EPOCH }) += 1
        };
        self.code_at[kernel as usize].fill(0);
        self.code_at_2m[kernel as usize].fill(0);
        self.code_on_1g[kernel as usize] = false;
        if kernel {
            self.kernel_nonglobal.clear();
        }
    }
    /// A page of a valid unit, at linear address `at`, is mapped by an entry that maps `size` bytes.
    fn note_large(&mut self, kernel: bool, at: u64, size: u64) {
        if size >= 1 << 30 {
            self.code_on_1g[kernel as usize] = true;
        } else if size > 4096 {
            let (w, bit) = Self::code_at_bit(at >> 21);
            self.code_at_2m[kernel as usize][w] |= bit;
        }
    }
    fn code_at_bit(page: u64) -> (usize, u64) {
        let h = (page ^ (page >> 16)) as usize & 0xffff;
        (h >> 6, 1 << (h & 63))
    }
    /// The unit of `slot` is valid in its epoch with its code at `delta`: the linear pages it depends on are noted
    /// (a flush of one of them moves the epoch). `look`: and a kernel unit's pages are looked at: if one is not
    /// global, writes of CR3 move the kernel's epoch from now on.
    fn note_valid(&mut self, slot: u32, delta: u64, look: bool) {
        let (n, kernel) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.pages.len(), u.key.cpl != 3)
        };
        // (as the unit's code is accessed when it runs: a kernel unit may be installed while user code runs)
        let (mode, user) = (PagingMode::of(&self.rt.st), !kernel);
        for k in 0..n {
            let (va, pa, _, _) = self.units[slot as usize].as_ref().unwrap().pages[k];
            let at = va.wrapping_add(delta);
            let (w, bit) = Self::code_at_bit(at >> 12);
            self.code_at[kernel as usize][w] |= bit;
            if look {
                let l = [Access::Execute, Access::Read].iter().find_map(|&a| {
                    paging::walk(&mode, &self.rt.mem, at, a, user)
                        .ok()
                        .filter(|l| l.page == pa)
                });
                if kernel
                    && !l.is_some_and(|l| l.global)
                    && self.kernel_nonglobal.last() != Some(&slot)
                {
                    self.kernel_nonglobal.push(slot);
                }
                self.note_large(kernel, at, l.map_or(u64::MAX, |l| l.size));
            }
        }
    }

    fn cell64(&self, at: u64) -> *mut u64 {
        self.rt.base.wrapping_add(at as usize) as *mut u64
    }
    fn cell(&self, at: u64) -> *mut u32 {
        self.rt.base.wrapping_add(at as usize) as *mut u32
    }

    /// The key of the code at `va` under the current mapping, if it can be fetched.
    fn key_at(&self, va: u64) -> Option<Key> {
        let st = &self.rt.st;
        let cpl = st.cpl();
        // (the page the first stage is running code from)
        if self.warm.page.va == va & !0xfff && self.warm.page.cpl == cpl {
            return Some(Key {
                pa: self.warm.page.pa | (va & 0xfff),
                cpl,
            });
        }
        let l = paging::walk(
            &PagingMode::of(st),
            &self.rt.mem,
            va,
            Access::Execute,
            cpl == 3,
        )
        .ok()?;
        Some(Key {
            pa: l.page | (va & 0xfff),
            cpl,
        })
    }

    /// The slot of the unit with this key (allocated if new; empty until the unit is translated).
    /// The slot of the unit with this key (`va`: where its code is now; if this makes the slot, the unit is
    /// translated as if its code were there for good).
    fn slot_of(&mut self, key: Key, va: u64) -> u32 {
        if let Some(&s) = self.by_key.get(&key) {
            return s;
        }
        let (slot, orig) = self.world.slot_of(key, va);
        if self.units.len() <= slot as usize {
            self.units.resize_with(slot as usize + 1, || None);
        }
        let cell = self.rt.ctx + rt::CELLS_OFF + slot as u64 * rt::CELL_BYTES;
        self.host.reserve(slot);
        self.units[slot as usize] = Some(Box::new(UnitInfo {
            key,
            orig,
            cell,
            pages: Vec::new(),
            translated: false,
            lo: 0,
            hi: 0,
            entries: Vec::new(),
            jump_targets: Vec::new(),
            misses: 0,
            retranslate_at: FIRST_RETRANSLATION,
            fresh_targets: 0,
            entry_keys: Vec::new(),
            insns: 0,
            wasm: 0,
            version: 0,
            table: (0, 0),
        }));
        self.by_key.insert(key, slot);
        slot
    }

    /// The context block from the architectural state, before translated code runs.
    fn to_ctx(&mut self) {
        let (rt, st) = (&*self.rt, &self.rt.st);
        unsafe {
            for r in 0..16 {
                *rt.ctx64(ctx::GPR + 8 * r as u64) = st.gpr[r];
            }
            *rt.ctx64(ctx::RIP) = st.rip;
            *rt.ctx32(ctx::FK) = 0; // the flags as they are
            *rt.ctx32(ctx::FSZ) = 8;
            *rt.ctx64(ctx::FR) = st.rflags & rflags::ARITH;
            *rt.ctx64(ctx::RFLAGS_OTHER) = st.rflags & !rflags::ARITH;
            *rt.ctx64(ctx::FS_BASE) = st.seg[seg::FS].base;
            *rt.ctx64(ctx::GS_BASE) = st.seg[seg::GS].base;
            *rt.ctx64(ctx::KGS_BASE) = st.sys.kernel_gs_base;
            *rt.ctx32(ctx::EXC) = 0;
            *rt.ctx32(ctx::STEP) = 0;
            *rt.ctx32(ctx::DEPTH) = 0;
            *rt.ctx32(ctx::CALLT) = 0;
            *rt.ctx32(ctx::JSLOT) = 0;
            *rt.ctx32(ctx::WHY) = 0;
            for k in 0..6 {
                *(rt.ctx64(ctx::SEL) as *mut u16).add(k) = st.seg[k].selector;
            }
            *rt.ctx64(ctx::CR2) = st.sys.cr2;
            std::ptr::copy_nonoverlapping(
                st.fpu.xmm.as_ptr() as *const u8,
                rt.ctx64(ctx::XMM) as *mut u8,
                256,
            );
        }
    }

    /// The architectural state from the context block, after translated code left.
    fn from_ctx(&mut self) {
        let rt = &mut *self.rt;
        unsafe {
            for r in 0..16 {
                rt.st.gpr[r] = *rt.ctx64(ctx::GPR + 8 * r as u64);
            }
            rt.st.rip = *rt.ctx64(ctx::RIP);
            // (translated kernel code runs swapgs)
            rt.st.seg[seg::GS].base = *rt.ctx64(ctx::GS_BASE);
            rt.st.sys.kernel_gs_base = *rt.ctx64(ctx::KGS_BASE);
            let arith = materialize(
                *rt.ctx32(ctx::FK),
                *rt.ctx32(ctx::FSZ),
                *rt.ctx64(ctx::FA),
                *rt.ctx64(ctx::FB),
                *rt.ctx64(ctx::FR),
                *rt.ctx64(ctx::FX),
            );
            rt.st.rflags =
                (*rt.ctx64(ctx::RFLAGS_OTHER) & !rflags::ARITH) | (arith & rflags::ARITH);
            std::ptr::copy_nonoverlapping(
                rt.ctx64(ctx::XMM) as *const u8,
                rt.st.fpu.xmm.as_mut_ptr() as *mut u8,
                256,
            );
        }
    }

    /// Forget the translation in a slot (the slot stays the unit's).
    fn kill(&mut self, slot: u32) {
        let Some(Some(u)) = self.units.get_mut(slot as usize) else {
            return;
        };
        if !u.translated {
            return;
        }
        u.translated = false;
        unsafe { *(self.rt.base.wrapping_add(u.cell as usize) as *mut u32) = 0 };
        for (_, pa, _, _) in std::mem::take(&mut u.pages) {
            self.world.release(self.me, pa);
            if let Some(v) = self.rt.code_pages.get_mut(&pa) {
                v.retain(|e| e.0 != slot);
                if v.is_empty() {
                    self.rt.code_pages.remove(&pa);
                }
            }
        }
        // (the dispatcher's table of recent entries needs nothing: its entries check the verification word)
        for k in std::mem::take(&mut u.entry_keys) {
            if self.entry_of.get(&k).is_some_and(|e| e.0 == slot) {
                self.entry_of.remove(&k);
            }
        }
        self.host.clear(slot);
    }

    /// Units whose code was written, by translated code or by anyone else, are dead.
    fn drop_written(&mut self) {
        // (looked at on every turn of the dispatcher: mostly there is nothing)
        if self.rt.dirty_units.is_empty() && !self.written.1.load(Ordering::SeqCst) {
            return;
        }
        self.written.1.store(false, Ordering::SeqCst);
        // (the two lists change places, so that neither is allocated again each time)
        let mut written = std::mem::take(&mut self.written_spare);
        written.clear();
        std::mem::swap(&mut written, &mut *self.written.0.lock().unwrap());
        for &(addr, len) in &written {
            if self.rt.code_pages.is_empty() {
                break;
            }
            let (mut a, end) = (addr, addr + len);
            while a < end {
                let n = (4096 - (a & 0xfff)).min(end - a);
                self.rt.code_written(a, n);
                a += n;
            }
        }
        self.written_spare = written;
        for slot in std::mem::take(&mut self.rt.dirty_units) {
            if self.units[slot as usize]
                .as_ref()
                .is_some_and(|u| u.translated)
            {
                self.kill(slot);
                // what was built from the old bytes is nobody's any more
                {
                    let version = self.units[slot as usize].as_ref().unwrap().version;
                    let mut recipes = self.world.recipes.lock().unwrap();
                    if recipes.get(&slot).is_some_and(|r| r.version <= version) {
                        recipes.remove(&slot);
                    }
                }
                // what was learned about its jumps was learned from the old code
                let u = self.units[slot as usize].as_mut().unwrap();
                u.jump_targets.clear();
                u.misses = 0;
                u.retranslate_at = FIRST_RETRANSLATION;
                self.heat.remove(&u.key);
            }
        }
    }

    /// Can the unit run under the current mapping, with its code at its original place plus `delta`?
    fn verify(&mut self, slot: u32, delta: u64) -> bool {
        let u = self.units[slot as usize].as_ref().unwrap();
        if !u.translated {
            return false;
        }
        let cell = u.cell;
        let st = &self.rt.st;
        let mode = PagingMode::of(st);
        let user = st.cpl() == 3;
        // (form T: a page of a jump table is data: it is mapped for reading, not for execution)
        let ucpl = u.key.cpl;
        let mut all_global = true;
        // (pages mapped by more than 4 KiB: where, and how much the entry maps)
        let mut large: Vec<(u64, u64)> = Vec::new();
        let ok = u.pages.iter().all(|&(va, pa, _, _)| {
            [Access::Execute, Access::Read].iter().any(|&a| {
                match paging::walk(&mode, &self.rt.mem, va.wrapping_add(delta), a, user) {
                    Ok(l) if l.page == pa => {
                        all_global &= l.global;
                        if l.size > 4096 {
                            large.push((va.wrapping_add(delta), l.size));
                        }
                        true
                    }
                    _ => false,
                }
            })
        });
        if ok {
            for (at, size) in large {
                self.note_large(ucpl != 3, at, size);
            }
            if ucpl != 3 && !all_global {
                self.kernel_nonglobal.push(slot);
            }
            unsafe {
                *self.cell(cell) = self.epoch_of(ucpl);
                *self.cell64(cell + 8) = delta;
            }
            self.note_valid(slot, delta, false);
        }
        ok
    }

    /// Can this vCPU take the unit's recipe as it is: made for every vCPU, with every entry this vCPU has learned,
    /// and its pages mapped here as they were where it was made? `no_poorer`: and with no fewer entries than the
    /// translation this vCPU has now.
    fn can_take(&self, slot: u32, delta: u64, no_poorer: bool) -> bool {
        let Some(r) = self.world.recipes.lock().unwrap().get(&slot).cloned() else {
            return false;
        };
        let u = self.units[slot as usize].as_ref().unwrap();
        if !(r.cbase == 0 || r.cbase == self.rt.ctx)
            || !u.jump_targets.iter().all(|a| r.more.contains(a))
        {
            return false;
        }
        if no_poorer && u.translated && r.entries.len() < u.entries.len() {
            return false;
        }
        r.pages
            .iter()
            .all(|&(va, pa, _, _)| self.page_is_at(va, pa, delta))
    }

    /// Is the page that was at `va` when a unit was made, physical page `pa`, mapped at `va + delta` now, for
    /// execution or (form T: a page of a jump table is data) for reading?
    /// (2026-11-23: taking another vCPU's recipe asked for execution only. A unit with a jump table on a data page
    /// could then never be taken: every vCPU translated it for itself, each translation was a newer recipe, and
    /// the others followed it by translating again, without end. `verify` has had this rule since form T.)
    fn page_is_at(&self, va: u64, pa: u64, delta: u64) -> bool {
        let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
        [Access::Execute, Access::Read].iter().any(|&a| {
            paging::walk(&mode, &self.rt.mem, va.wrapping_add(delta), a, user)
                .is_ok_and(|l| l.page == pa)
        })
    }

    /// Is the address the vCPU has arrived at (`key`, linear `rip`) an entry of a recipe some vCPU has made? Then:
    /// the unit's slot, and where the unit's code is now relative to where it was translated.
    fn known_elsewhere(&mut self, key: Key, rip: u64) -> Option<(u32, u64)> {
        let slot = *self.world.entry_slots.read().unwrap().get(&key)?;
        let r = self.world.recipes.lock().unwrap().get(&slot).cloned()?;
        let e = *r.entries.iter().find(|&&e| {
            r.pages
                .iter()
                .find(|p| p.0 == e & !0xfff)
                .is_some_and(|p| p.1 | (e & 0xfff) == key.pa)
        })?;
        let (ukey, orig) = *self.world.slot_info.lock().unwrap().get(slot as usize)?;
        if ukey.cpl != key.cpl {
            return None;
        }
        let s = self.slot_of(ukey, orig);
        (s == slot).then(|| (s, rip.wrapping_sub(e)))
    }

    /// The unit is verified for the current mapping with this delta.
    fn verified(&self, slot: u32, delta: u64) -> bool {
        let u = self.units[slot as usize].as_ref().unwrap();
        let cell = u.cell;
        unsafe { *self.cell(cell) == self.epoch_of(u.key.cpl) && *self.cell64(cell + 8) == delta }
    }

    /// Translate (or translate again) the function of this slot, whose code is now at its original place plus
    /// `delta`. `inside` (an address as if the code were at its original place): translate only if this address is
    /// inside the function's code; it becomes an entry.
    fn translate(
        &mut self,
        slot: u32,
        machine: &mut dyn Machine,
        inside: Option<u64>,
        delta: u64,
    ) -> bool {
        // (form S2: a unit that has a translation keeps running it until the new one is installed, which only an
        // installation at once gives: its module is not handed to the compiling thread)
        let was = self.units[slot as usize]
            .as_ref()
            .is_some_and(|u| u.translated);
        // Form U1: a first translation is asked of the thread that translates; the first stage runs the code
        // until the module is installed
        // (form U2: a translation again too; the unit's present translation runs until the new one is installed)
        if inside.is_none() && self.world.offthread.load(Ordering::Relaxed) {
            if self.inflight.contains(&slot)
                || self
                    .pending
                    .iter()
                    .any(|p| p.units.iter().any(|x| x.0 == slot))
            {
                return true;
            }
            // (a recipe that has every entry this vCPU learned is taken as it is, here: that is no translation)
            let own = self.units[slot as usize]
                .as_ref()
                .unwrap()
                .jump_targets
                .clone();
            let ctx = self.rt.ctx;
            let taken = self
                .world
                .recipes
                .lock()
                .unwrap()
                .get(&slot)
                .is_some_and(|r| {
                    (r.cbase == 0 || r.cbase == ctx) && own.iter().all(|a| r.more.contains(a))
                });
            if !self.too_big.contains(&slot) && !taken {
                if was {
                    self.replacing.insert(slot);
                }
                self.ask(slot, delta);
                return true;
            }
        }
        match self.build(slot, machine, inside, delta) {
            Built::Done(ok) => ok,
            Built::Fn(p) => {
                let mut all = vec![*p];
                self.followers(&mut all, machine);
                self.finish(all, !was);
                true
            }
        }
    }

    fn item(&self, slot: u32, delta: u64) -> Item {
        let u = self.units[slot as usize].as_ref().unwrap();
        // (as `build`: the entries of the unit's last recipe, then those this vCPU learned)
        let mut more: Vec<u64> = self
            .world
            .recipes
            .lock()
            .unwrap()
            .get(&slot)
            .map(|r| r.more.clone())
            .unwrap_or_default();
        for a in &u.jump_targets {
            if !more.contains(a) {
                more.push(*a);
            }
        }
        Item {
            slot,
            key: u.key,
            orig: u.orig,
            delta,
            more,
        }
    }

    /// Form U1: ask the thread that translates for the unit of `slot`, with the warm units that would be taken
    /// along (as `followers` chooses them).
    fn ask(&mut self, slot: u32, delta: u64) {
        let mut items = vec![self.item(slot, delta)];
        let cpl = self.rt.st.cpl();
        let mode = PagingMode::of(&self.rt.st);
        let warm = self.hot * 8 / WARM_DIV;
        let mut tried = 0;
        while items.len() < 16 && tried < 64 {
            let Some((key, va)) = self.warm_q.pop() else {
                break;
            };
            tried += 1;
            if key.cpl != cpl || self.heat.get(&key).is_none_or(|h| *h < warm) {
                continue;
            }
            let Ok(l) = paging::walk(&mode, &self.rt.mem, va, Access::Execute, cpl == 3) else {
                continue;
            };
            if l.page | (va & 0xfff) != key.pa {
                continue;
            }
            let s = self.slot_of(key, va);
            let u = self.units[s as usize].as_ref().unwrap();
            if u.translated
                || items.iter().any(|p| p.slot == s)
                || self.inflight.contains(&s)
                || self.too_big.contains(&s)
                || self.world.recipes.lock().unwrap().contains_key(&s)
            {
                continue;
            }
            let delta = va.wrapping_sub(u.orig);
            self.heat.remove(&key);
            items.push(self.item(s, delta));
        }
        if self.warm_q.len() > 8192 {
            self.warm_q.drain(..4096);
        }
        for it in &items {
            self.inflight.insert(it.slot);
        }
        let cbase = if self.world.peers.lock().unwrap().len() == 1
            && self.rt.ctx + rt::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let job = Job {
            me: self.me,
            items,
            st: self.rt.st.clone(),
            mem: self.rt.mem.clone(),
            cbase,
            tbase: self.host.table_base(),
        };
        self.world.jobs.lock().unwrap().push_back(job);
        self.world.jobs_cv.notify_one();
    }

    /// Form U1: take what the thread that translates made for this vCPU: the modules wait for the threads that
    /// compile ahead as S2's do.
    fn take_done(&mut self) {
        let mine: Vec<DoneJob> = {
            let mut d = self.world.done.lock().unwrap();
            let (m, rest): (Vec<DoneJob>, Vec<DoneJob>) = std::mem::take(&mut *d)
                .into_iter()
                .partition(|x| x.me == self.me);
            *d = rest;
            self.world.done_n.store(d.len() as u32, Ordering::SeqCst);
            m
        };
        for d in mine {
            for s in &d.slots {
                self.inflight.remove(s);
            }
            for (slot, more) in d.more {
                // (form U2: a unit translated again keeps its present translation until the new one is installed)
                if !self.replacing.contains(&slot) {
                    self.kill(slot);
                }
                if let Some(Some(u)) = self.units.get_mut(slot as usize) {
                    u.jump_targets = more;
                }
            }
            for k in d.known {
                self.known_fn.insert(k);
            }
            for (slot, big) in d.failed {
                if big {
                    self.too_big.insert(slot);
                }
            }
            if d.units.is_empty() {
                continue;
            }
            self.stats.modules += 1;
            self.pending.push(PendingModule {
                flag: d.flag,
                at: d.at,
                len: d.len,
                units: d.units,
            });
        }
    }

    /// Form S1 (土台: flycast-wasm, ps2web, pico-risc-v, unkernel put several blocks into one module). A module costs
    /// the host a fixed time whatever is in it, so a translation takes along the units that are warm (called half
    /// as often as makes a unit translated) and mapped here now: they go into the same module.
    fn followers(&mut self, all: &mut Vec<Prepared>, machine: &mut dyn Machine) {
        const MOST: usize = 16;
        const BYTES: usize = 512 << 10;
        let cpl = self.rt.st.cpl();
        let mode = PagingMode::of(&self.rt.st);
        let warm = self.hot * 8 / WARM_DIV;
        let mut bytes = all[0].out.body.len();
        let mut tried = 0;
        while all.len() < MOST && bytes < BYTES && tried < 4 * MOST {
            let Some((key, va)) = self.warm_q.pop() else {
                break;
            };
            tried += 1;
            if key.cpl != cpl || self.heat.get(&key).is_none_or(|h| *h < warm) {
                continue;
            }
            // (the same code is mapped where it was seen)
            let Ok(l) = paging::walk(&mode, &self.rt.mem, va, Access::Execute, cpl == 3) else {
                continue;
            };
            if l.page | (va & 0xfff) != key.pa {
                continue;
            }
            let slot = self.slot_of(key, va);
            let u = self.units[slot as usize].as_ref().unwrap();
            if u.translated || all.iter().any(|p| p.slot == slot) {
                continue;
            }
            let delta = va.wrapping_sub(u.orig);
            self.heat.remove(&key);
            if let Built::Fn(p) = self.build(slot, machine, None, delta) {
                bytes += p.out.body.len();
                all.push(*p);
            }
        }
        if self.warm_q.len() > 8192 {
            self.warm_q.drain(..4096);
        }
    }

    /// Form S1: one module of the units' functions; each unit's recipe and its installation.
    /// Form S2 (`defer`): the module is handed to the thread that compiles ahead, if the host has one; the units
    /// are installed when it reports (`install_compiled`), and run by the first stage until then.
    fn finish(&mut self, all: Vec<Prepared>, defer: bool) {
        let wasm = module_of(&all, self.world.space.shared_memory());
        let (at, len) = (self.world.store_alloc(wasm.len() as u64), wasm.len() as u64);
        self.world.space.store_put(at, &wasm);
        let module = Arc::new(Stored {
            world: Arc::downgrade(&self.world),
            at,
            len,
        });
        self.stats.modules += 1;
        let mut made: Vec<(u32, Arc<Recipe>, u64)> = Vec::with_capacity(all.len());
        // (the marks on the pages are held until the units are installed here, or the module is handed over)
        let mut helds = Vec::with_capacity(all.len());
        for (k, p) in all.into_iter().enumerate() {
            let Prepared {
                slot,
                delta,
                out,
                entries,
                table,
                lo,
                hi,
                insns,
                pages,
                callees,
                cbase,
                code,
                _held,
            } = p;
            helds.push(_held);
            let size = out.body.len() as u64;
            // the recipe, with what was built from it, for all vCPUs
            let recipe = {
                let mut recipes = self.world.recipes.lock().unwrap();
                let version = self.world.versions[slot as usize].fetch_add(1, Ordering::SeqCst) + 1;
                // (2026-11-24) `code` is what the translation read (see `build`). It was read again from memory here:
                // when another vCPU wrote the code between the translation's reading and this one (V8's GC writes the
                // new address of a moved object into the instructions of its JIT code, from its helper threads), the
                // recipe was a translation of the old bytes that said it was made from the new ones. Every comparison
                // of the recipe with memory then passed, here and on the vCPUs that took the recipe; and the note
                // of the write was looked at before the unit was installed (the module was at the compiling
                // thread), so nothing dropped it. Found through Node at 4 processors: about once in 12 starts the
                // guest's node ran JIT code with the old address of a moved function and crashed.
                let recipe = Arc::new(Recipe {
                    version,
                    more: self.units[slot as usize]
                        .as_ref()
                        .unwrap()
                        .jump_targets
                        .clone(),
                    entries,
                    table,
                    module: module.clone(),
                    index: k as u32,
                    size,
                    lo,
                    hi,
                    code,
                    pages,
                    insns,
                    callees,
                    cbase,
                });
                self.world.note_entries(
                    slot,
                    self.units[slot as usize].as_ref().unwrap().key.cpl,
                    &recipe.entries,
                    &recipe.pages,
                );
                recipes.insert(slot, recipe.clone());
                recipe
            };
            made.push((slot, recipe, delta));
        }
        if defer {
            let flag = self.world.alloc(4, 4);
            let block = self.world.compile_ctx();
            if self
                .host
                .precompile(at, len, made.len() as u32, flag as u32, block as u32)
            {
                // (no page is kept marked for a recipe alone: the bytes are compared when the units are installed)
                self.pending.push(PendingModule {
                    flag,
                    at,
                    len,
                    units: made,
                });
                return;
            }
        }
        let mut fns = Vec::with_capacity(made.len());
        for (slot, recipe, delta) in &made {
            self.install_books(*slot, recipe, *delta);
            fns.push((*slot, recipe.index));
        }
        if let Err(e) = self.host.install_fns(&fns, at, len) {
            panic!("the module of {} units was rejected: {e}", fns.len());
        }
        // (the units hold their pages now: are the bytes the ones the recipes were made from?)
        for (slot, r, _) in &made {
            let same = r
                .pages
                .iter()
                .zip(&r.code)
                .all(|(&(_, pa, first, _), was)| {
                    let mut now = vec![0u8; was.len()];
                    self.rt.mem.read(pa + first as u64, &mut now).is_ok() && now == *was
                });
            if !same {
                self.kill(*slot);
                let mut recipes = self.world.recipes.lock().unwrap();
                if recipes.get(slot).is_some_and(|x| x.version == r.version) {
                    recipes.remove(slot);
                }
            }
        }
        drop(helds);
    }

    /// Form S2: install the units of the modules the compiling thread has reported.
    fn install_compiled(&mut self) {
        let mut k = 0;
        while k < self.pending.len() {
            // SAFETY: a word of the arena, in the linear memory (the compiling thread stores to it)
            let done = unsafe {
                &*(self.rt.base.wrapping_add(self.pending[k].flag as usize) as *const AtomicU32)
            }
            .load(Ordering::Acquire)
                != 0;
            if !done {
                k += 1;
                continue;
            }
            let p = self.pending.swap_remove(k);
            let mut fns = Vec::with_capacity(p.units.len());
            let mut installed = Vec::with_capacity(p.units.len());
            for (slot, r, delta) in &p.units {
                // (the unit got a translation another way meanwhile, or a newer recipe)
                let u = self.units[*slot as usize].as_ref().unwrap();
                // (form U2: the translation it replaces goes now)
                let replace = self.replacing.remove(slot);
                if (u.translated && !replace)
                    || self.world.versions[*slot as usize].load(Ordering::SeqCst) != r.version
                {
                    continue;
                }
                if replace {
                    self.kill(*slot);
                }
                self.install_books(*slot, r, *delta);
                // where the code is mapped now: if not where it was translated (another address space is current),
                // the unit is verified when it is next entered
                if !self.verify(*slot, *delta) {
                    let cell = self.units[*slot as usize].as_ref().unwrap().cell;
                    unsafe { *self.cell(cell) = 0 };
                }
                fns.push((*slot, r.index));
                installed.push((*slot, r.clone()));
            }
            if fns.is_empty() {
                continue;
            }
            if let Err(e) = self.host.install_fns(&fns, p.at, p.len) {
                panic!("the module of {} units was rejected: {e}", fns.len());
            }
            // (the pages are marked now, and what is written from now on is heard of: are the bytes the ones the
            // recipes were made from?)
            for (slot, r) in installed {
                let same = r
                    .pages
                    .iter()
                    .zip(&r.code)
                    .all(|(&(_, pa, first, _), was)| {
                        let mut now = vec![0u8; was.len()];
                        self.rt.mem.read(pa + first as u64, &mut now).is_ok() && now == *was
                    });
                if !same {
                    self.kill(slot);
                    let mut recipes = self.world.recipes.lock().unwrap();
                    if recipes.get(&slot).is_some_and(|x| x.version == r.version) {
                        recipes.remove(&slot);
                    }
                }
            }
        }
    }

    fn build(
        &mut self,
        slot: u32,
        machine: &mut dyn Machine,
        inside: Option<u64>,
        delta: u64,
    ) -> Built {
        if self.too_big.contains(&slot) {
            return Built::Done(false);
        }
        let (key, orig) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.key, u.orig)
        };
        // How another vCPU translated this unit, if one has: translated the same way, the bytes are the same, and
        // the host compiles them once for all. That is possible when the recipe has every entry this vCPU has
        // learned; otherwise this vCPU makes a new recipe, with the entries of both.
        let own = self.units[slot as usize]
            .as_ref()
            .unwrap()
            .jump_targets
            .clone();
        let recipe = self.world.recipes.lock().unwrap().get(&slot).cloned();
        if let Some(r) = recipe.as_ref().filter(|r| {
            (r.cbase == 0 || r.cbase == self.rt.ctx)
                && own.iter().chain(inside.iter()).all(|a| r.more.contains(a))
        }) {
            // what another vCPU built is this vCPU's too, if the same code is mapped here
            if r.pages
                .iter()
                .all(|&(va, pa, _, _)| self.page_is_at(va, pa, delta))
            {
                self.kill(slot);
                self.units[slot as usize].as_mut().unwrap().jump_targets = r.more.clone();
                self.install(slot, r, delta);
                // (the pages are marked now, and what is written from now on is heard of: are the bytes the ones
                // the recipe was made from?)
                let same = r
                    .pages
                    .iter()
                    .zip(&r.code)
                    .all(|(&(_, pa, first, _), was)| {
                        let mut now = vec![0u8; was.len()];
                        self.rt.mem.read(pa + first as u64, &mut now).is_ok() && now == *was
                    });
                if !same {
                    self.kill(slot);
                    let mut recipes = self.world.recipes.lock().unwrap();
                    if recipes.get(&slot).is_some_and(|x| x.version == r.version) {
                        recipes.remove(&slot);
                    }
                    drop(recipes);
                    return self.build(slot, machine, inside, delta);
                }
                self.stats.adopted += 1;
                return Built::Done(true);
            }
        }
        // (2026-11-23) A recipe that lacks nothing but a page mapped here (its other pages are where it says, or
        // mapped elsewhere): the unit is not translated again. The first stage runs the code, which reads the page as
        // the guest does (and so has it mapped); the recipe is taken once the page is there.
        if let Some(r) = &recipe
            && (r.cbase == 0 || r.cbase == self.rt.ctx)
            && own.iter().chain(inside.iter()).all(|a| r.more.contains(a))
        {
            let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
            let unmapped = r
                .pages
                .iter()
                .find(|&&(va, pa, _, _)| !self.page_is_at(va, pa, delta))
                .is_some_and(|&(va, _, _, _)| {
                    paging::walk(
                        &mode,
                        &self.rt.mem,
                        va.wrapping_add(delta),
                        Access::Read,
                        user,
                    )
                    .is_err()
                });
            if unmapped {
                return Built::Done(false);
            }
        }
        let mut more: Vec<u64> = match &recipe {
            Some(r) => r
                .more
                .iter()
                .chain(own.iter().filter(|a| !r.more.contains(a)))
                .copied()
                .collect(),
            None => own,
        };
        let st = self.rt.st.clone();
        let mem = self.rt.mem.clone();
        // per linear page: the physical page and the bytes of code on it
        let mut pages: Vec<(u64, u64, u16, u16)> = Vec::new();
        let mode = PagingMode::of(&st);
        let user = st.cpl() == 3;
        let (world, me) = (self.world.clone(), self.me);
        // the marks this translation holds on the pages it reads, until it ends (the unit, once installed, holds
        // its own)
        let held = std::cell::RefCell::new(Held(self.world.clone(), Vec::new(), self.me));
        // The bytes of each page as this translation reads them: taken once, after the page is marked (from then on
        // a write to it is heard of). Instructions are decoded from them, and the recipe keeps them as the code it
        // was made from: what is compared with memory when a unit is installed.
        let snaps: std::cell::RefCell<HashMap<u64, Box<[u8; 4096]>>> = Default::default();
        let _ = &machine;
        let _ = &st;
        let mut decode = |va: u64| -> Option<Instruction> {
            let at = va.wrapping_add(delta);
            let l = paging::walk(&mode, &mem, at, Access::Execute, user).ok()?;
            // code must be in RAM
            mem.locate(l.page, 4096)?;
            if !snap_marked(&snaps, &held, &world, me, &mem, l.page) {
                return None;
            }
            let o = (at & 0xfff) as usize;
            let n0 = (4096 - o).min(15);
            let mut buf = [0u8; 15];
            buf[..n0].copy_from_slice(&snaps.borrow()[&l.page][o..o + n0]);
            let mut n = n0;
            let mut second = None;
            if n0 < 15 {
                // (the bytes may run into the next page, if it is there to execute)
                if let Ok(l2) = paging::walk(
                    &mode,
                    &mem,
                    (at & !0xfff).wrapping_add(4096),
                    Access::Execute,
                    user,
                ) {
                    if mem.locate(l2.page, 4096).is_some()
                        && snap_marked(&snaps, &held, &world, me, &mem, l2.page)
                    {
                        buf[n0..15].copy_from_slice(&snaps.borrow()[&l2.page][..15 - n0]);
                        n = 15;
                        second = Some(l2.page);
                    }
                }
            }
            let i = iced_x86::Decoder::with_ip(64, &buf[..n], va, iced_x86::DecoderOptions::NONE)
                .decode();
            if i.is_invalid() {
                return None;
            }
            let end = va + i.len() as u64;
            let mut a = va;
            while a < end {
                let page = a & !0xfff;
                let upto = end.min(page + 4096);
                let (first, last) = ((a - page) as u16, (upto - page) as u16);
                match pages.iter_mut().find(|p| p.0 == page) {
                    Some(p) => {
                        p.2 = p.2.min(first);
                        p.3 = p.3.max(last);
                    }
                    None => {
                        let pa = if page == va & !0xfff { l.page } else { second? };
                        pages.push((page, pa, first, last));
                    }
                }
                a = upto;
            }
            Some(i)
        };
        // (the jump tables of the function: read-only data of the program, read as it is now)
        let (mem3, st3) = (self.rt.mem.clone(), self.rt.st.clone());
        let mut read32 = |va: u64| -> Option<u32> {
            let mode = PagingMode::of(&st3);
            let at = va.wrapping_add(delta);
            if at & 0xfff > 0xffc {
                return None;
            }
            let l = paging::walk(&mode, &mem3, at, Access::Read, st3.cpl() == 3).ok()?;
            let mut b = [0u8; 4];
            let o = (at & 0xfff) as usize;
            // (a page this translation has taken: its bytes as taken)
            match snaps.borrow().get(&l.page) {
                Some(page) => b.copy_from_slice(&page[o..o + 4]),
                None => mem3.read(l.page | (at & 0xfff), &mut b).ok()?,
            }
            Some(u32::from_le_bytes(b))
        };
        // a direct jump to a known function, to before this function's entry or far beyond it, is a tail call
        let known = &self.known_fn;
        let leaves = |t: u64| {
            t != orig
                && (known.contains(&(key.cpl, t.wrapping_add(delta)))
                    || t < orig
                    || t - orig > 0x1_0000)
        };
        // (Measured: taking only executed code into a unit made the units of the Python workload 2.6 times smaller
        // and the workload 4 s slower, with six times the retranslations; and each vCPU's units then differed.
        // The whole function is taken.)
        let mut found =
            unit::discover(orig, &more, &mut decode, &is_terminal, &leaves, &mut read32);
        if let Some(a) = inside {
            // an instruction found from the entry, or an address between the function's instructions that the
            // search did not reach (it is reached through a jump table) with no known function entry in between
            let has = found.as_ref().is_some_and(|u| (u.lo..u.hi).contains(&a));
            if !has {
                return Built::Done(false);
            }
            if !more.contains(&a) {
                more.push(a);
                found =
                    unit::discover(orig, &more, &mut decode, &is_terminal, &leaves, &mut read32);
            }
        }
        drop(decode);
        self.kill(slot);
        self.units[slot as usize].as_mut().unwrap().jump_targets = more;
        let Some(mut unit) = found else {
            return Built::Done(false);
        };
        let cpl = key.cpl;
        // direct callees: their slots (a callee whose entry cannot be fetched now is reached through the dispatcher)
        let mut callees: Vec<u64> = Vec::new();
        let mut calls: std::collections::HashSet<u64> = Default::default();
        for b in &unit.blocks {
            for i in &b.insns {
                use iced_x86::FlowControl as F;
                let fc = i.flow_control();
                if is_terminal(i) {
                    continue;
                }
                if fc == F::Call {
                    calls.insert(i.near_branch_target());
                }
                if fc == F::Call
                    || (matches!(fc, F::UnconditionalBranch | F::ConditionalBranch)
                        && !unit.index.contains_key(&i.near_branch_target()))
                {
                    callees.push(i.near_branch_target());
                }
            }
        }
        callees.sort_unstable();
        callees.dedup();
        // (target as translated -> slot, and the callee's own original entry address)
        let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
        for t in callees {
            let now = t.wrapping_add(delta);
            if let Ok(l) = paging::walk(&mode, &mem, now, Access::Execute, user) {
                let s = self.slot_of(
                    Key {
                        pa: l.page | (t & 0xfff),
                        cpl,
                    },
                    now,
                );
                callee_slots.insert(t, (s, self.units[s as usize].as_ref().unwrap().orig));
                if calls.contains(&t) && self.known_fn.insert((cpl, now)) {
                    self.world.known.lock().unwrap().insert((cpl, now));
                }
            }
        }
        let mut slot_for = |t: u64| callee_slots.get(&t).copied();
        let tbase = self.host.table_base();
        let world = self.world.clone();
        let mut op_index = |op: rt::Op| world.op_index(op);
        // the entries are final from here
        emit::settle_entries(&mut unit, &is_terminal);
        let mut table = unit
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&unit.entries, unit.lo));
        // Form T: for each table of the guest that the function jumps through (`jmp [T + index*8]`), 256 more
        // cells: the entry of the unit that cell of the guest's table leads to, as read now (none: !0)
        let mut gotos: Vec<u64> = Vec::new();
        if let Some((_, cells)) = table.as_mut() {
            use iced_x86::{Mnemonic, OpKind, Register};
            for b in &unit.blocks {
                let Some(i) = b.insns.last() else { continue };
                if i.mnemonic() != Mnemonic::Jmp
                    || i.op0_kind() != OpKind::Memory
                    || i.memory_base() != Register::None
                    || i.memory_index() == Register::None
                    || i.memory_index_scale() != 8
                {
                    continue;
                }
                let t = i.memory_displacement64();
                if gotos.contains(&t) || gotos.len() >= 4 {
                    continue;
                }
                // the table is part of what the translation depends on: its pages are watched and verified as the
                // code's are (a write to them is heard of; the bytes are compared when the unit is verified again)
                let (mut a, end) = (t, t + 8 * 256);
                let mut whole = true;
                while a < end {
                    let page = a & !0xfff;
                    let upto = end.min(page + 4096);
                    let (first, last) = ((a - page) as u16, (upto - page) as u16);
                    match pages.iter_mut().find(|p| p.0 == page) {
                        Some(p) => {
                            p.2 = p.2.min(first);
                            p.3 = p.3.max(last);
                        }
                        None => match paging::walk(
                            &mode,
                            &mem,
                            page.wrapping_add(delta),
                            Access::Read,
                            user,
                        ) {
                            Ok(l)
                                if mem.locate(l.page, 4096).is_some()
                                    && snap_marked(&snaps, &held, &world, me, &mem, l.page) =>
                            {
                                pages.push((page, l.page, first, last));
                            }
                            _ => whole = false,
                        },
                    }
                    a = upto;
                }
                if !whole {
                    continue;
                }
                for k in 0..256u64 {
                    let target = match (read32(t + 8 * k), read32(t + 8 * k + 4)) {
                        (Some(lo), Some(hi)) => ((hi as u64) << 32 | lo as u64).wrapping_sub(delta),
                        _ => u64::MAX,
                    };
                    cells.push((unit.entry_index(target).unwrap_or(u32::MAX), 0));
                }
                gotos.push(t);
            }
        }

        // form M3 (guard): in the cells, the top bit of an entry's index says that the entry was planned at another
        // depth of the stack than the one the unit's indirect jumps leave with
        if cpl == 3 {
            if let (Some((t, cells)), Some(off)) =
                (table.as_mut(), emit::entries_off_plan(&unit, &is_terminal))
            {
                let hashed = t.mask as usize + 1;
                for (n, c) in cells.iter_mut().enumerate() {
                    if n < hashed {
                        if c.0 != u32::MAX && off[c.1 as usize] {
                            c.1 |= 1 << 31;
                        }
                    } else if c.0 != u32::MAX && off[c.0 as usize] {
                        c.0 |= 1 << 31;
                    }
                }
            }
        }
        // form A1: while the engine has one vCPU, its block is written into the code as a constant, if all of it lies
        // below 2 GiB (V-19: a larger displacement costs two instructions an access). With several vCPUs the code is
        // the same for all of them and reaches the block through the global, as before
        let cbase = if self.world.peers.lock().unwrap().len() == 1
            && self.rt.ctx + rt::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let out = emit::emit(
            &mut unit,
            &is_terminal,
            cpl == 3,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            &gotos,
            &mut slot_for,
            &mut op_index,
            cbase,
        );
        // (V8 compiles no function of more than 7,654,321 bytes: such a function stays with the first stage)
        if out.over || out.body.len() > 7_000_000 {
            self.too_big.insert(slot);
            return Built::Done(false);
        }
        let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
        callees.sort_unstable();
        let (entries, lo, hi, insns) = (unit.entries.clone(), unit.lo, unit.hi, unit.insns as u32);
        // the bytes the unit was translated from, as read
        let code: Option<Vec<Vec<u8>>> = {
            let taken = snaps.borrow();
            pages
                .iter()
                .map(|&(_, pa, first, last)| {
                    taken
                        .get(&pa)
                        .map(|b| b[first as usize..last as usize].to_vec())
                })
                .collect()
        };
        let Some(code) = code else {
            return Built::Done(false);
        };
        Built::Fn(Box::new(Prepared {
            slot,
            delta,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase,
            code,
            _held: held.into_inner(),
        }))
    }

    /// Make the unit of `slot` what `r` built (the module is compiled by the host, here alone).
    fn install(&mut self, slot: u32, r: &Recipe, delta: u64) {
        self.install_books(slot, r, delta);
        let fns = vec![(slot, r.index)];
        if let Err(e) = self.host.install_fns(&fns, r.module.at, r.module.len) {
            panic!("the module of the unit in slot {slot} was rejected: {e}");
        }
    }

    /// Make the unit of `slot` what `r` built, but for handing the module to the host: note where its code and its
    /// entries are. The unit's code is mapped at its original place plus `delta` (checked by the caller).
    fn install_books(&mut self, slot: u32, r: &Recipe, delta: u64) {
        let (key, orig) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.key, u.orig)
        };
        // the slots the code calls exist in this vCPU's table
        for &c in &r.callees {
            self.host.reserve_once(c);
        }
        if let Some((_, cells)) = &r.table {
            // this vCPU's table of entries by address
            let u = self.units[slot as usize].as_mut().unwrap();
            if u.table.1 < cells.len() as u64 {
                let room = cells.len() as u64;
                u.table = (self.world.alloc(room * 8, 8), room);
                self.world.arena_used[1].fetch_add(room * 8, Ordering::SeqCst);
            }
            let (at, cell) = (u.table.0, u.cell);
            let p = self.rt.base.wrapping_add(at as usize) as *mut (u32, u32);
            for (k, c) in cells.iter().enumerate() {
                // SAFETY: the table has room for the cells, in the linear memory
                unsafe { *p.add(k) = *c };
            }
            unsafe { *self.cell(cell + 16) = at as u32 };
        }
        for &(_, pa, first, last) in &r.pages {
            // (the page is known to all as holding code since the unit was first built)
            self.world.protect(self.me, pa);
            self.rt
                .code_pages
                .entry(pa)
                .or_default()
                .push((slot, first, last));
        }
        // (nothing remembered lets a page of the unit's code be written directly: every vCPU dropped that when the
        // page first got code, and remembers no such thing of a page that holds code)
        let cpl = key.cpl;
        let page_of = |va: u64| {
            r.pages
                .iter()
                .find(|p| p.0 == va & !0xfff)
                .map(|p| p.1 | (va & 0xfff))
        };
        let mut entry_keys = Vec::with_capacity(r.entries.len());
        for (k, &e) in r.entries.iter().enumerate() {
            if let Some(pa) = page_of(e) {
                // (an address that is an entry of an older unit too goes to this one)
                self.entry_of.insert(Key { pa, cpl }, (slot, k as u32));
                self.xl_count = self.xl_count.wrapping_add(1);
                entry_keys.push(Key { pa, cpl });
            }
        }
        self.rt.by_pa.insert((key.pa, key.cpl), (slot, orig));
        let epoch = self.epoch_of(key.cpl);
        let u = self.units[slot as usize].as_mut().unwrap();
        if u.hi != 0 {
            self.stats.retranslated += 1;
        }
        u.pages = r.pages.clone();
        u.entry_keys = entry_keys;
        u.insns = r.insns;
        u.version = r.version;
        u.wasm = r.size as u32;
        u.translated = true;
        u.lo = r.lo;
        u.hi = r.hi;
        u.entries = r.entries.clone();
        u.misses = 0;
        let cell = u.cell;
        unsafe {
            *self.cell(cell) = epoch;
            *self.cell(cell + 4) += 1;
            *self.cell64(cell + 8) = delta;
        }
        self.note_valid(slot, delta, true);
        self.stats.units += 1;
        self.stats.wasm_bytes += r.size;
        if delta != 0 {}
    }

    /// A unit jumped indirectly to a place inside itself that is not one of its entries. Remember it, and translate
    /// the function again with it as an entry when enough such jumps have been seen. False: the target is not
    /// inside the unit.
    /// (`target`: as if the code were at its original place; `delta`: where it is now)
    fn learn(
        &mut self,
        slot: u32,
        target: u64,
        weight: u32,
        delta: u64,
        machine: &mut dyn Machine,
    ) -> bool {
        let u = self.units[slot as usize].as_mut().unwrap();
        if !u.translated || !(u.lo..u.hi).contains(&target) || u.entries.contains(&target) {
            return false;
        }
        let new = !u.jump_targets.contains(&target);
        if new && u.jump_targets.len() < 4096 {
            u.jump_targets.push(target);
            u.fresh_targets += 1;
        }
        u.misses += weight;
        // (translating a large function again is expensive, and the new code starts in the compiler's first tier:
        // each time, four times as many arrivals are waited for. Measured: waiting for 32 arrivals before the first
        // time and eight times as many after made the first Python run 3 to 5 s slower: 37 M instructions went to
        // the reference instead of 23 M.)
        // Form C2: a large unit waits longer before it is translated again: about as many arrivals as make up for
        // translating and compiling its bytes once more (measured: about 0.04 s per MB of wasm on the vCPU's thread;
        // an arrival that leaves the unit for the first stage, about 1.5 microseconds). (The form of unkernel's
        // regions: grown only along an edge taken often, a threshold per KiB of the module.)
        let need = u.retranslate_at.max(u.wasm / 32);
        // Form C3: a unit above this size is closed: it is not translated again for places learned later (the
        // first stage runs from them). (unkernel's regions: one that is full is not grown.)
        const CLOSED_ABOVE: u32 = 256 << 10;
        if u.wasm > CLOSED_ABOVE {
            return true;
        }
        if u.fresh_targets > 0 && u.misses >= need {
            u.retranslate_at = (u.retranslate_at * 4).min(1 << 20);
            u.fresh_targets = 0;
            self.translate(slot, machine, None, delta);
        }
        true
    }

    fn apply_effects(&mut self) {
        // (2026-11-24: only if the instruction reported an effect. What changes the mapping or the privilege level
        // reports one; these were forgotten after every instruction the reference ran, and the next lookup walked
        // the paging structures again.)
        if self.effects.is_empty() {
            return;
        }
        // (where the page of the instruction pointer is may have changed)
        self.warm.page.va = u64::MAX;
        self.interp.forget_pages();
        // (the list keeps its room: taken and dropped, it was allocated again by the next instruction that reports
        // an effect. Sampled, Go at 16 processors: allocating and freeing were 1.5% of the vCPUs' time.)
        let mut effects = std::mem::take(&mut self.effects);
        for e in effects.drain(..) {
            if matches!(
                e,
                SysEffect::TlbFlushAll | SysEffect::TlbFlushNonGlobal | SysEffect::TlbFlushPage(_)
            ) {
                // The mapping may have changed: units are verified again before they next run. (2026-11-23: every
                // unit was, after each of these. Counted, Go at 16 processors: 2.1 M flushes of one page, all but
                // 1,055 of user data; 1.7 M writes of CR3; 883 M verifications again, 399 M of kernel units.)
                match e {
                    // one page: only if a unit valid now has code or a jump table on it
                    SysEffect::TlbFlushPage(va) => {
                        let (w, bit) = Self::code_at_bit(va >> 12);
                        let (w2, bit2) = Self::code_at_bit(va >> 21);
                        let hit = |me: &Self, k: usize| {
                            me.code_at[k][w] & bit != 0
                                || me.code_at_2m[k][w2] & bit2 != 0
                                || me.code_on_1g[k]
                        };
                        let (user, kernel) = (hit(self, 0), hit(self, 1));
                        if user {
                            self.move_epoch(false);
                        }
                        if kernel {
                            self.move_epoch(true);
                        }
                        self.rt.tlb_flush_page(va)
                    }
                    // (form X: a write of CR3: the translations of global pages stay; so do the kernel's units,
                    // while all of them are on global pages)
                    SysEffect::TlbFlushNonGlobal => {
                        self.move_epoch(false);
                        // (the kernel units on pages that are not global: their verification words are cleared)
                        for slot in std::mem::take(&mut self.kernel_nonglobal) {
                            if let Some(u) = self.units[slot as usize].as_ref() {
                                unsafe { *self.cell(u.cell) = 0 };
                            }
                        }
                        self.rt.tlb_flush_nonglobal();
                    }
                    _ => {
                        self.move_epoch(false);
                        self.move_epoch(true);
                        self.rt.tlb_flush();
                    }
                }
            }
        }
        self.effects = effects;
    }

    fn ref_step(&mut self, machine: &mut dyn Machine, i: &Instruction) -> Step {
        let mut fills = std::mem::take(&mut self.warm.fills);
        let r = {
            let mut tm = first::TableMem {
                base: self.rt.base,
                tlb: self.rt.tlb,
                walk: WalkMem {
                    mem: self.mem(),
                    platform: machine,
                },
                fills: &mut fills,
            };
            crate::step::step_known(&mut self.rt.st, &mut tm, i, false, &mut self.effects)
        };
        for (va, len, write) in fills.drain(..) {
            self.rt.tlb_fill(va, len, write);
        }
        self.warm.fills = fills;
        r
    }

    /// The first stage (form C1, see `interp.rs`): run code that is not translated from RIP on, block by block.
    /// `fresh`: the dispatcher has just seen that RIP is not an entry of a translated unit. Returns how many
    /// instructions were run, whether the last was a call, whether RIP is inside a line (the stage stopped for
    /// another reason than a transfer of control), and what the last step said if not `Done`.
    fn warm_run(
        &mut self,
        machine: &mut dyn Machine,
        fresh: bool,
    ) -> (u32, bool, bool, Option<Step>) {
        let r = self.warm_blocks(machine, fresh);
        self.interp.lazy.flush(&mut self.rt.st);
        self.stats.interpreted += r.0 as u64;
        r
    }

    fn warm_blocks(
        &mut self,
        machine: &mut dyn Machine,
        mut fresh: bool,
    ) -> (u32, bool, bool, Option<Step>) {
        use blocks::{K, Out};
        const MOST: u32 = 256;
        let mut n = 0u32;
        let mut call = false;
        // the last instruction run transferred control: RIP is the target of something
        let mut arrived = false;
        loop {
            let st = &self.rt.st;
            if !st.long_mode_code() || st.interrupt_shadow {
                return (n, call, false, None);
            }
            if n >= MOST || self.attention().load(Ordering::Relaxed) != 0 {
                return (n, call, n > 0 && !arrived, None);
            }
            let rip = st.rip;
            let cpl = st.cpl();
            let pi = (rip >> 12) as usize & (blocks::PAGES - 1);
            if self.interp.pages[pi].va != rip & !0xfff || self.interp.pages[pi].cpl != cpl {
                let Ok(l) = paging::walk(
                    &PagingMode::of(st),
                    &self.rt.mem,
                    rip,
                    Access::Execute,
                    cpl == 3,
                ) else {
                    return (n, call, n > 0 && !arrived, None);
                };
                let Some(off) = self.rt.mem.locate(l.page, 4096) else {
                    return (n, call, n > 0 && !arrived, None);
                };
                self.interp.pages[pi] = blocks::Page {
                    va: rip & !0xfff,
                    cpl,
                    pa: l.page,
                    store: off,
                };
            }
            let pg = self.interp.pages[pi];
            // (the dispatcher's `key_at` uses the page the first stage is running code from)
            self.warm.page = first::CodePage {
                va: pg.va,
                cpl: pg.cpl,
                pa: pg.pa,
                store: pg.store,
            };
            let o = (rip & 0xfff) as usize;
            if o > 4096 - 16 {
                // (the bytes may run into the next page: the general way)
                return (n, call, n > 0 && !arrived, None);
            }
            let pa = pg.pa | o as u64;
            let slot = blocks::Interp::slot(pa, rip);
            // (the page is RAM, and a block lies inside its page)
            let at = pg.store + o as u64;
            let b = self.interp.table[slot];
            let valid = b.pa == pa
                && b.rip == rip
                && b.cpl == cpl
                && self.rt.mem.store_matches(
                    at,
                    &self.interp.raw[b.raw as usize..b.raw as usize + b.bytes as usize],
                );
            if !valid {
                if !self
                    .interp
                    .build(slot, pa, rip, cpl, &self.rt.mem, at, is_sys_cached)
                {
                    return (n, call, n > 0 && !arrived, None);
                }
            }
            let b = &mut self.interp.table[slot];
            if arrived {
                // An arrival from inside the stage goes on without the dispatcher only at an address that is not
                // an entry of a translated unit (looked up once per change of the entries); the first and every
                // sixteenth are reported, so that the dispatcher's count of arrivals goes on.
                if b.checked != self.xl_count {
                    if self.entry_of.contains_key(&Key { pa, cpl }) {
                        self.interp.left_unchecked += 1;
                        return (n, call, false, None);
                    }
                    b.checked = self.xl_count;
                }
                // (the first arrival is reported too: the dispatcher learns the targets of calls from it)
                let first = b.arrivals == 0;
                b.arrivals = b.arrivals.wrapping_add(1);
                if first || b.arrivals & 15 == 0 {
                    self.heat_weight = if first { 1 } else { 16 };
                    self.interp.reported += 1;
                    return (n, call, false, None);
                }
                self.interp.chained += 1;
            } else if fresh {
                b.checked = self.xl_count;
            }
            fresh = false;
            let (first, nops, rip0) = (b.first as usize, b.n as usize, b.rip);
            let env = blocks::Env {
                tlb: self
                    .rt
                    .base
                    .wrapping_add(self.rt.tlb[(cpl == 3) as usize] as usize)
                    as *const rt::TlbEntry,
                mem: &self.rt.mem as *const PhysMem,
                store_at: self.rt.mem.store_at(),
                code: pg.store,
            };
            let mut k = 0usize;
            loop {
                let out = blocks::run_ops(
                    &mut self.rt.st,
                    &mut self.interp.lazy,
                    &self.interp.ops[first..first + nops],
                    k,
                    usize::MAX,
                    rip0,
                    &env,
                );
                match out {
                    Out::End => {
                        n += (nops - k) as u32;
                        self.interp.by_handler += (nops - k) as u64;
                        call = false;
                        arrived = false;
                        break;
                    }
                    Out::Taken { k: j, call: c } => {
                        n += (j - k + 1) as u32;
                        self.interp.by_handler += (j - k + 1) as u64;
                        call = c;
                        arrived = true;
                        self.warm.lines += 1;
                        break;
                    }
                    Out::Cut(j) => {
                        n += (j - k + 1) as u32;
                        self.interp.by_handler += (j - k + 1) as u64;
                        call = false;
                        arrived = false;
                        break;
                    }
                    Out::Paused(j) => {
                        n += (j - k) as u32;
                        self.interp.by_handler += (j - k) as u64;
                        if j > k {
                            call = false;
                            arrived = false;
                        }
                        k = j;
                    }
                    Out::Slow(j) => {
                        n += (j - k) as u32;
                        self.interp.by_handler += (j - k) as u64;
                        if j > k {
                            call = false;
                            arrived = false;
                        }
                        return (n, call, n > 0 && !arrived, None);
                    }
                    Out::Ref(j) => {
                        n += (j - k) as u32;
                        self.interp.by_handler += (j - k) as u64;
                        let i = self.interp.insns[first + j];
                        if self.interp.ops[first + j].kind == K::Ref {
                            self.interp.by_reference += 1;
                            *self.interp.ref_hist.entry(i.mnemonic()).or_insert(0) += 1;
                        } else {
                            self.interp.missed += 1;
                        }
                        self.interp.lazy.flush(&mut self.rt.st);
                        let r = self.ref_step(machine, &i);
                        n += 1;
                        call = matches!(
                            i.flow_control(),
                            iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
                        );
                        arrived = false;
                        let fx = !self.effects.is_empty();
                        if fx {
                            self.apply_effects();
                        }
                        if !matches!(r, Step::Done) {
                            return (n, call, false, Some(r));
                        }
                        if self.rt.st.rip != i.next_ip() {
                            self.warm.lines += 1;
                            return (n, call, false, None);
                        }
                        if fx
                            || j + 1 >= nops
                            || self.rt.st.interrupt_shadow
                            || !self.rt.st.long_mode_code()
                        {
                            break;
                        }
                        k = j + 1;
                    }
                }
            }
        }
    }

    /// Before this vCPU uses what it remembers that lets it write pages directly (in translated code, or in the
    /// first stage): pages that got code since it last looked are no longer written that way, and the others can
    /// see that it has taken note. `seen` is set back to `u64::MAX` when it stops using it.
    fn take_note(&mut self) {
        loop {
            let g = self.world.generation.load(Ordering::SeqCst);
            if self.taken_note != g {
                let pages: Vec<u64> = self.world.code_log.lock().unwrap()
                    [self.taken_note as usize..g as usize]
                    .to_vec();
                if pages.len() > 64 {
                    self.rt.tlb_flush();
                } else {
                    for pa in pages {
                        self.rt.tlb_unwrite(pa);
                    }
                }
                self.taken_note = g;
            }
            self.seen.store(g, Ordering::SeqCst);
            if self.world.generation.load(Ordering::SeqCst) == g {
                break;
            }
        }
    }

    fn attention(&self) -> &AtomicU32 {
        // SAFETY: the word is in the context block, in the linear memory
        unsafe { &*(self.rt.ctx32(ctx::ATTN) as *const AtomicU32) }
    }
}

impl Vcpu for WarmVcpu {
    type Isa = crate::X86_64;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut (dyn Machine + '_)) -> Exit {
        loop {
            self.stats.turns += 1;
            // (an exchange is a locked instruction: mostly there is nothing to take)
            let attn = if self.attention().load(Ordering::SeqCst) != 0 {
                self.attention().swap(0, Ordering::SeqCst)
            } else {
                0
            };
            if attn & ATTN_STOP != 0 {
                return Exit::Stopped;
            }
            // the guest-physical map changed (a frame buffer moved with its BAR), or a device's shared memory was
            // placed or taken away (`PhysMem::placements`): what is remembered of pages goes. Translated code stays:
            // it is found by physical address and its bytes, and code where something was placed was reported
            // written.
            let (map, placed) = (self.rt.mem.generation(), self.rt.mem.placements());
            if map != self.map_seen || placed != self.placements_seen {
                (self.map_seen, self.placements_seen) = (map, placed);
                self.warm.page.va = u64::MAX;
                self.interp.forget_pages();
                self.move_epoch(false);
                self.move_epoch(true);
                self.rt.tlb_flush();
            }
            self.drop_written();
            // Form U1
            if self.world.done_n.load(Ordering::Relaxed) != 0 {
                self.take_done();
            }
            // (2026-11-26) the host has modules for this thread (see `CodeHost::inbox`): asked when a module this
            // vCPU waits for is compiled, and every 64 turns (recipes of other vCPUs are taken at any time)
            if (self.stats.turns & 63 == 0
                || self.pending.iter().any(|p| {
                    unsafe { &*(self.rt.base.wrapping_add(p.flag as usize) as *const AtomicU32) }
                        .load(Ordering::Acquire)
                        != 0
                }))
                && self.host.inbox()
            {
                return Exit::Stopped;
            }
            // Form S2
            if !self.pending.is_empty() {
                self.install_compiled();
            }
            if self.rt.st.activity == Activity::Shutdown {
                return Exit::Shutdown;
            }
            // (form I: translated code is told when an interrupt may be waiting that could not be delivered: its
            // next `sti` is then run by the reference, which keeps the one-instruction shadow)
            if self.rt.st.rflags & rflags::IF != 0 && !self.rt.st.interrupt_shadow {
                unsafe { *self.rt.ctx32(ctx::DEFER) = 0 };
            } else if attn != 0 {
                unsafe { *self.rt.ctx32(ctx::DEFER) = 1 };
            }
            if self.rt.st.rflags & rflags::IF != 0 && !self.rt.st.interrupt_shadow {
                if let Some(v) = machine.pending_interrupt() {
                    machine.acknowledge_interrupt(v);
                    self.interrupts += 1;

                    let mem = self.mem();
                    let mut wm = WalkMem {
                        mem,
                        platform: machine,
                    };
                    let r = deliver_interrupt(&mut self.rt.st, &mut wm, v, &mut self.effects);
                    self.apply_effects();
                    self.at_call = true;
                    match r {
                        Step::Done | Step::Halted => continue,
                        Step::Shutdown => return Exit::Shutdown,
                        Step::Unsupported(what) => {
                            return Exit::Unsupported {
                                pc: self.rt.st.rip,
                                what,
                            };
                        }
                    }
                }
            }
            if self.rt.st.activity == Activity::Halted {
                return Exit::Halted;
            }
            // translated code, if RIP is an entry of a unit that can run now
            let rip = self.rt.st.rip;
            let at_call = std::mem::take(&mut self.at_call);
            let by_jump = std::mem::take(&mut self.by_jump);
            let straight = std::mem::take(&mut self.straight);
            let mut run = None;
            // Form C1: arrivals the first stage did not report are counted with this one; whether RIP was seen
            // not to be an entry of a translated unit
            let weight = std::mem::replace(&mut self.heat_weight, 1);
            let xl0 = self.xl_count;
            let mut not_entry = false;
            if !straight && self.rt.st.long_mode_code() && !self.rt.st.interrupt_shadow {
                if let Some(key) = self.key_at(rip) {
                    // (slot, entry, delta) of the entry at RIP, if RIP is one
                    let at_entry = |me: &Self| {
                        me.entry_of.get(&key).map(|&(slot, idx)| {
                            (
                                slot,
                                idx,
                                rip.wrapping_sub(
                                    me.units[slot as usize].as_ref().unwrap().entries[idx as usize],
                                ),
                            )
                        })
                    };
                    // (another vCPU has made a newer recipe of the unit: this one follows it)
                    // (2026-11-23: only if that recipe can be taken as it is here, and has no fewer entries than
                    // the translation this vCPU runs. Following used to translate when it could not be taken, for
                    // instance because a page the recipe reads, a jump table, is not mapped yet in the process
                    // this vCPU runs: that made a newer recipe again, which the others followed in the same way.
                    // Measured: Go at 16 processors, one function of 2,281 instructions translated 9,616 times in
                    // 150 s; Node at 4, 5.5 GB of wasm in 200 s. Neither workload finished.)
                    if let Some((slot, _, delta)) = at_entry(self) {
                        let newest = self.world.versions[slot as usize].load(Ordering::SeqCst);
                        if self.units[slot as usize].as_ref().unwrap().version != newest {
                            if self.can_take(slot, delta, true) {
                                self.translate(slot, machine, None, delta);
                            } else {
                                self.units[slot as usize].as_mut().unwrap().version = newest;
                            }
                        }
                    }
                    match at_entry(self) {
                        Some((slot, idx, delta)) => {
                            if self.verified(slot, delta) || self.verify(slot, delta) {
                                run = Some((slot, idx, delta));
                            }
                        }
                        // (inside a function whose jump there was just learned: not the start of anything)
                        None if self.no_heat && !at_call => not_entry = true,
                        None => {
                            not_entry = true;
                            // a function is translated when it has been called often enough; code that the
                            // dispatcher keeps arriving at some other way, when that has happened much more often
                            if at_call && !by_jump && self.known_fn.insert((key.cpl, rip)) {
                                self.world.known.lock().unwrap().insert((key.cpl, rip));
                            }
                            // (2026-11-23) the first arrival here: a recipe another vCPU made is taken at once
                            // (2026-11-24) and again each time the count of arrivals passes a power of two: a recipe
                            // made after this vCPU first arrived was taken only when its own count became hot.
                            // Counted: 13% of the instructions the first stage ran in Rust at 8 processors were at
                            // the entries of units another vCPU had a recipe for that could be taken here.
                            let inc = (if at_call { 8 } else { 1 }) * weight;
                            let before0 = self.heat.get(&key).copied().unwrap_or(0);
                            // (2026-11-26, `TAKE_HEAT`): only from that heat on. In Chromium an installation costs
                            // about 3.8 ms (Node: 0.45 ms): `new WebAssembly.Module` validates every byte again.
                            if (before0 == 0 || (before0 + inc).ilog2() > before0.ilog2())
                                && (before0 + inc) as u64 >= TAKE_HEAT
                            {
                                if let Some((s, delta)) = self.known_elsewhere(key, rip) {
                                    if !self.too_big.contains(&s)
                                        && self.can_take(s, delta, true)
                                        && self.translate(s, machine, None, delta)
                                    {
                                        run = at_entry(self)
                                            .filter(|&(slot, _, delta)| self.verified(slot, delta));
                                    }
                                }
                            }
                            let h = self.heat.entry(key).or_insert(0);
                            let before = *h;
                            *h += (if at_call { 8 } else { 1 }) * weight;
                            // Form S1: a function that has become warm may be taken along by a translation
                            let warm = self.hot * 8 / WARM_DIV;
                            if at_call
                                && !by_jump
                                && before < warm
                                && *h >= warm
                                && *h < self.hot * 8
                            {
                                self.warm_q.push((key, rip));
                            }
                            if *h >= self.hot * 8 {
                                self.heat.remove(&key);
                                // An address that is not the target of a call is, most likely, inside a function
                                // (the head of its hottest loop): it becomes an entry of that function's unit. Only
                                // if no known function contains it is it translated as if a function began there.
                                let outer = (!self.known_fn.contains(&(key.cpl, rip)))
                                    .then(|| {
                                        self.known_fn
                                            .range(
                                                (key.cpl, rip.saturating_sub(0x1_0000))
                                                    ..(key.cpl, rip),
                                            )
                                            .next_back()
                                            .copied()
                                    })
                                    .flatten()
                                    .and_then(|(_, f)| self.key_at(f).map(|k| (k, f)));
                                let mut done = false;
                                if let Some((fkey, f)) = outer {
                                    let fslot = self.slot_of(fkey, f);
                                    let u = self.units[fslot as usize].as_ref().unwrap();
                                    let delta = f.wrapping_sub(u.orig);
                                    let inside = rip.wrapping_sub(delta);
                                    if u.translated && (u.lo..u.hi).contains(&inside) {
                                        // the function is translated already: the address is collected, and the
                                        // function translated again when enough have been
                                        self.learn(fslot, inside, self.hot * 8, delta, machine);
                                        done = true;
                                    } else if self.inflight.contains(&fslot)
                                        || self
                                            .pending
                                            .iter()
                                            .any(|p| p.units.iter().any(|x| x.0 == fslot))
                                    {
                                        // (form S2: the function's module is being compiled: the address is
                                        // looked at again when it has become hot once more)
                                        done = true;
                                    } else if !u.translated {
                                        done = self.translate(fslot, machine, Some(inside), delta);
                                    }
                                }
                                if !done {
                                    let slot = self.slot_of(key, rip);
                                    let delta = rip.wrapping_sub(
                                        self.units[slot as usize].as_ref().unwrap().orig,
                                    );
                                    self.translate(slot, machine, None, delta);
                                }
                                run = at_entry(self)
                                    .filter(|&(slot, _, delta)| self.verified(slot, delta));
                            }
                        }
                    }
                }
            }
            if let Some((mut slot, mut idx, mut delta)) = run {
                {
                    let cell = self.units[slot as usize].as_ref().unwrap().cell;
                    let generation = unsafe { *self.cell(cell + 4) };
                    self.recent[(rip >> 1) as usize & (RECENT - 1)] =
                        (rip, self.rt.st.cpl(), slot, idx, cell, generation, delta);
                }
                // Pages that got code since this vCPU last looked: what it remembers of them might let it write
                // them directly. While it is inside translated code, the others can see that it has taken note.
                self.take_note();
                self.to_ctx();
                self.rt.machine =
                    unsafe { std::mem::transmute::<&mut dyn Machine, *mut dyn Machine>(machine) };
                rt::CURRENT.with(|c| c.set(&mut *self.rt));
                let cpl = self.rt.st.cpl();
                loop {
                    unsafe {
                        *self.rt.ctx32(ctx::ENTRY) = idx;
                        *self.rt.ctx64(ctx::DELTA) = delta;
                    }
                    // Form E2: through the function that catches what the glue throws
                    unsafe { *self.rt.ctx32(ctx::ENTER) = self.rt.tbase + slot };
                    let status = self.host.call(rt::GLUE_BASE as u32);
                    self.stats.entries += 1;
                    let reason = if status == EXITED {
                        unsafe { *self.rt.ctx32(ctx::WHY) }
                    } else {
                        rt::why::RETURNED
                    };
                    self.stats.back[reason as usize] += 1;
                    // The short path: the guest function returned (or went to another known entry), nothing asks
                    // for attention, and where it continues is an entry found recently that is still verified.
                    // The context block stays the truth; the architectural state is not rebuilt.
                    let simple = matches!(
                        reason,
                        rt::why::RETURNED
                            | rt::why::INDIRECT_JUMP
                            | rt::why::CALLEE_LEFT
                            | rt::why::NO_UNIT
                    );
                    if !simple
                        || unsafe {
                            *self.rt.ctx32(ctx::ATTN)
                                | *self.rt.ctx32(ctx::EXC)
                                | *self.rt.ctx32(ctx::STEP)
                        } != 0
                    {
                        break;
                    }
                    let next = unsafe { *self.rt.ctx64(ctx::RIP) };
                    let mut r = self.recent[(next >> 1) as usize & (RECENT - 1)];
                    if r.0 != next || r.1 != cpl || unsafe { *self.cell(r.4 + 4) } != r.5 {
                        // (2026-11-24) The table of recent entries has another address at this place (or the unit
                        // there was translated again): the entry is looked up here, as a full turn does, and the
                        // short path goes on. Leaving for a full turn cost about 2.6 microseconds (the state is
                        // rebuilt and written back, the notes are looked at, the entry is looked up) each time.
                        // Counted, Go at 16 processors: of 400 M ends of the short path, 279 M were for this.
                        // What a full turn does more is left to it: an address that is no entry (the first stage
                        // runs it, and it is counted towards a translation), and a unit another vCPU has made a
                        // newer recipe of.
                        let found = self
                            .key_at(next)
                            .and_then(|key| self.entry_of.get(&key).copied())
                            .and_then(|(slot, idx)| {
                                let u = self.units[slot as usize].as_ref().unwrap();
                                (u.version
                                    == self.world.versions[slot as usize].load(Ordering::SeqCst))
                                .then(|| {
                                    (
                                        slot,
                                        idx,
                                        u.cell,
                                        next.wrapping_sub(u.entries[idx as usize]),
                                    )
                                })
                            });
                        let Some((slot, idx, cell, delta)) = found else {
                            break;
                        };
                        r = (
                            next,
                            cpl,
                            slot,
                            idx,
                            cell,
                            unsafe { *self.cell(cell + 4) },
                            delta,
                        );
                        self.recent[(next >> 1) as usize & (RECENT - 1)] = r;
                    }
                    // (2026-11-23) The unit is the one found for this address (the same translation: its count is
                    // unchanged), but it was last verified in an earlier epoch, or with its code elsewhere: it is
                    // verified again here. That used to end the short path: the next turn of the dispatcher walked
                    // to the address, looked the entry up, verified, and rebuilt and wrote back the whole state.
                    // Counted, Go at 16 processors: 344 M verifications again of user units, of 768 M turns: after
                    // every switch of address space each unit returned to is verified once.
                    if unsafe { *self.cell(r.4) } != self.epoch_of(r.1)
                        || unsafe { *self.cell64(r.4 + 8) } != r.6
                    {
                        if !self.verify(r.2, r.6) {
                            break;
                        }
                    }
                    unsafe {
                        *self.rt.ctx32(ctx::CALLT) = 0;
                        *self.rt.ctx32(ctx::DEPTH) = 0;
                    }
                    (slot, idx, delta) = (r.2, r.3, r.6);
                    self.stats.chained += 1;
                }
                rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
                self.seen.store(u64::MAX, Ordering::SeqCst);
                self.rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Machine;
                self.from_ctx();
                self.no_heat = false;
                if unsafe { *self.rt.ctx32(ctx::WHY) } == rt::why::INDIRECT_JUMP {
                    let jslot = unsafe { *self.rt.ctx32(ctx::JSLOT) };
                    // (the unit that jumped left its delta)
                    let d = unsafe { *self.rt.ctx64(ctx::DELTA) };
                    let target = self.rt.st.rip.wrapping_sub(d);
                    if jslot != 0 && self.learn(jslot - 1, target, 1, d, machine) {
                        self.no_heat = true;
                    }
                }
                if let Some(e) = self.rt.pending.take() {
                    let mem = self.mem();
                    let mut wm = WalkMem {
                        mem,
                        platform: machine,
                    };
                    let r = deliver_exception(&mut self.rt.st, &mut wm, e, &mut self.effects);
                    self.apply_effects();
                    self.at_call = true;
                    match r {
                        Step::Done | Step::Halted => {}
                        Step::Shutdown => return Exit::Shutdown,
                        Step::Unsupported(what) => {
                            return Exit::Unsupported {
                                pc: self.rt.st.rip,
                                what,
                            };
                        }
                    }
                    continue;
                }
                self.at_call = unsafe { *self.rt.ctx32(ctx::CALLT) } != 0;
                self.by_jump = unsafe { *self.rt.ctx32(ctx::CALLT) } == 2;
                if unsafe { *self.rt.ctx32(ctx::STEP) } == 0 {
                    continue;
                }
                // the unit stopped in front of an instruction it does not translate: fall through to the reference
            }

            if run.is_none() {
                // (the first stage writes through the remembered translations, as translated code does)
                self.take_note();
                let (n, call, straight, last) =
                    self.warm_run(machine, not_entry && self.xl_count == xl0);
                self.seen.store(u64::MAX, Ordering::SeqCst);
                if n > 0 {
                    self.at_call = call;
                    self.straight = straight;
                    match last {
                        None | Some(Step::Done) | Some(Step::Halted) => {}
                        Some(Step::Shutdown) => return Exit::Shutdown,
                        Some(Step::Unsupported(what)) => {
                            return Exit::Unsupported {
                                pc: self.rt.st.rip,
                                what,
                            };
                        }
                    }
                    continue;
                }
            }
            let mem = self.mem();
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            // (a call makes the next address the entry of a function)
            let decoded = crate::step::decode(&self.rt.st, &mut wm).ok();
            if run.is_some() {}
            let is_call = decoded.is_some_and(|i| {
                matches!(
                    i.flow_control(),
                    iced_x86::FlowControl::Call | iced_x86::FlowControl::IndirectCall
                ) && !is_terminal(&i)
            });
            self.at_call = is_call;
            let next_if_straight = decoded
                .filter(|i| i.flow_control() == iced_x86::FlowControl::Next && !is_terminal(i))
                .map(|i| i.next_ip());
            let mem = self.mem();
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            let r = step(&mut self.rt.st, &mut wm, &mut self.effects);
            self.stats.interpreted += 1;
            self.apply_effects();
            // (an exception delivered by the step, or a string instruction that is not finished, goes elsewhere)
            self.straight = matches!(r, Step::Done) && next_if_straight == Some(self.rt.st.rip);
            match r {
                Step::Done | Step::Halted => {}
                Step::Shutdown => return Exit::Shutdown,
                Step::Unsupported(what) => {
                    return Exit::Unsupported {
                        pc: self.rt.st.rip,
                        what,
                    };
                }
            }
        }
    }

    fn state(&mut self) -> ArchState {
        self.rt.st.clone()
    }
    fn set_state(&mut self, state: &ArchState) {
        self.rt.st = state.clone();
        self.warm.page.va = u64::MAX;
        self.interp.forget_pages();
        // whatever was assumed about the mapping is void
        self.move_epoch(false);
        self.move_epoch(true);
        self.rt.tlb_flush();
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Stop(self.rt.ctx32(ctx::ATTN) as *const AtomicU32))
    }
}

impl WarmVcpu {
    /// What the vCPU did, for the log (counts and the largest units).
    pub fn report(&self) -> String {
        let s = &self.stats;
        let back: Vec<String> = rt::why::NAMES
            .iter()
            .zip(s.back)
            .filter(|(_, k)| *k != 0)
            .map(|(n, k)| format!("{n} {k}"))
            .collect();
        format!(
            "the reference ran {} instructions; {} entries into translated code ({} on the short path); {} units \
             ({} KiB of wasm, {} translated again, {} taken from another processor's recipe) in {} modules; {} turns \
             of the dispatcher; back from translated code: {}",
            s.interpreted,
            s.entries,
            s.chained,
            s.units,
            s.wasm_bytes >> 10,
            s.retranslated,
            s.adopted,
            s.modules,
            s.turns,
            back.join(", ")
        )
    }
}

/// Form U1: read `out.len()` bytes at offset `off` of the physical page `pa` as first read in this translation
/// (a copy of each page is taken when it is first read: the translation and the bytes kept with it agree).
/// The bytes of the page at physical `pa` as a translation made by a vCPU first reads them: the page is marked
/// (`World::protect`: from then on a write to it is heard of, and the mark is held until the translation ends), then
/// its bytes are taken, once. False: the page cannot be read.
fn snap_marked(
    snaps: &std::cell::RefCell<HashMap<u64, Box<[u8; 4096]>>>,
    held: &std::cell::RefCell<Held>,
    world: &Arc<World>,
    me: usize,
    mem: &PhysMem,
    pa: u64,
) -> bool {
    if snaps.borrow().contains_key(&pa) {
        return true;
    }
    world.protect(me, pa);
    held.borrow_mut().1.push(pa);
    let mut b = Box::new([0u8; 4096]);
    if mem.read(pa, &mut b[..]).is_err() {
        return false;
    }
    snaps.borrow_mut().insert(pa, b);
    true
}

/// The module of some units: their functions in order (function `k` is unit `k`'s).
fn module_of(all: &[Prepared], shared_memory: bool) -> Vec<u8> {
    let bodies: Vec<&emit::Emitted> = all.iter().map(|p| &p.out).collect();
    emit::module(&bodies, shared_memory)
}

fn snap_read(
    snaps: &std::cell::RefCell<HashMap<u64, Box<[u8; 4096]>>>,
    mem: &PhysMem,
    pa: u64,
    off: usize,
    out: &mut [u8],
) {
    let mut s = snaps.borrow_mut();
    let page = s.entry(pa).or_insert_with(|| {
        let mut b = Box::new([0u8; 4096]);
        let _ = mem.read(pa, &mut b[..]);
        b
    });
    out.copy_from_slice(&page[off..off + out.len()]);
}

/// Form U1: one module of the job's units, made on the thread that translates.
fn run_job(world: &Arc<World>, host: &mut dyn CodeHost, job: Job) -> DoneJob {
    let mut known_new = Vec::new();
    let (mut all, mut codes, mut failed, mut more) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let slots: Vec<u32> = job.items.iter().map(|i| i.slot).collect();
    for it in &job.items {
        // (2026-11-23) Several vCPUs ask for the same unit, each in a job of its own, and the jobs wait in one
        // queue: by the time this one is taken, another may have made the unit's recipe. Counted, Rust at 8
        // processors: 4 to 5 thousand of 42 thousand recipes, a tenth to a sixth of the instructions translated,
        // were made for a unit that had a recipe with the same entries. The vCPU that asked takes that recipe when
        // it next arrives at the unit.
        if world
            .recipes
            .lock()
            .unwrap()
            .get(&it.slot)
            .is_some_and(|r| {
                (r.cbase == 0 || r.cbase == job.cbase) && it.more.iter().all(|a| r.more.contains(a))
            })
        {
            continue;
        }
        match build_off(world, &job, it, &mut known_new) {
            Ok((p, code, m)) => {
                more.push((it.slot, m));
                all.push(p);
                codes.push(code);
            }
            Err((big, m)) => {
                more.push((it.slot, m));
                failed.push((it.slot, big));
            }
        }
    }
    let mut d = DoneJob {
        me: job.me,
        flag: 0,
        at: 0,
        len: 0,
        handed: false,
        units: Vec::new(),
        more: Vec::new(),
        failed,
        known: known_new,
        guest_insns: 0,
        slots,
    };
    if all.is_empty() {
        d.more = more;
        return d;
    }
    let wasm = module_of(&all, world.space.shared_memory());
    let (at, len) = (world.store_alloc(wasm.len() as u64), wasm.len() as u64);
    world.space.store_put(at, &wasm);
    let module = Arc::new(Stored {
        world: Arc::downgrade(world),
        at,
        len,
    });
    for (k, (p, code)) in all.into_iter().zip(codes).enumerate() {
        let Prepared {
            slot,
            delta,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase,
            code: _,
            _held,
        } = p;
        d.guest_insns += insns as u64;
        let size = out.body.len() as u64;
        let m = more
            .iter()
            .find(|x| x.0 == slot)
            .map(|x| x.1.clone())
            .unwrap_or_default();
        let recipe = {
            let mut recipes = world.recipes.lock().unwrap();
            let version = world.versions[slot as usize].fetch_add(1, Ordering::SeqCst) + 1;
            let r = Arc::new(Recipe {
                version,
                more: m,
                entries,
                table,
                module: module.clone(),
                index: k as u32,
                size,
                lo,
                hi,
                code,
                pages,
                insns,
                callees,
                cbase,
            });
            if let Some(it) = job.items.iter().find(|i| i.slot == slot) {
                world.note_entries(slot, it.key.cpl, &r.entries, &r.pages);
            }
            recipes.insert(slot, r.clone());
            r
        };
        d.units.push((slot, recipe, delta));
    }
    d.more = more;
    let flag = world.alloc(4, 4);
    let block = world.compile_ctx();
    d.handed = host.precompile(at, len, d.units.len() as u32, flag as u32, block as u32);
    if !d.handed {
        // (installed at once by the vCPU, as if compiled ahead)
        unsafe { &*(world.space.base().wrapping_add(flag as usize) as *const AtomicU32) }
            .store(1, Ordering::Release);
    }
    (d.flag, d.at, d.len) = (flag, at, len);
    d
}

/// Form U1: `WarmVcpu::build` for the thread that translates: the same unit, from copies of the pages taken
/// as they are read (the vCPU compares them with the RAM when it installs the unit, after it has marked the pages).
/// Err: not translated (true: too large for the host), with the entries as learned.
fn build_off(
    world: &Arc<World>,
    job: &Job,
    it: &Item,
    known_new: &mut Vec<(u8, u64)>,
) -> Result<(Prepared, Vec<Vec<u8>>, Vec<u64>), (bool, Vec<u64>)> {
    let (st, mem, delta, orig, key, slot) = (&job.st, &job.mem, it.delta, it.orig, it.key, it.slot);
    let more: Vec<u64> = it.more.clone();
    let mode = PagingMode::of(st);
    let user = st.cpl() == 3;
    let snaps: std::cell::RefCell<HashMap<u64, Box<[u8; 4096]>>> = Default::default();
    let mut pages: Vec<(u64, u64, u16, u16)> = Vec::new();
    let mut decode = |va: u64| -> Option<Instruction> {
        let at = va.wrapping_add(delta);
        let l = paging::walk_peek(&mode, mem, at, Access::Execute, user).ok()?;
        mem.locate(l.page, 4096)?;
        let mut buf = [0u8; 15];
        let n0 = ((4096 - (at & 0xfff)) as usize).min(15);
        snap_read(&snaps, mem, l.page, (at & 0xfff) as usize, &mut buf[..n0]);
        let mut n = n0;
        let mut second = None;
        if n0 < 15 {
            if let Ok(l2) = paging::walk_peek(
                &mode,
                mem,
                (at & !0xfff).wrapping_add(4096),
                Access::Execute,
                user,
            ) {
                if mem.locate(l2.page, 4096).is_some() {
                    snap_read(&snaps, mem, l2.page, 0, &mut buf[n0..15]);
                    n = 15;
                    second = Some(l2.page);
                }
            }
        }
        let i =
            iced_x86::Decoder::with_ip(64, &buf[..n], va, iced_x86::DecoderOptions::NONE).decode();
        if i.is_invalid() {
            return None;
        }
        let end = va + i.len() as u64;
        let mut a = va;
        while a < end {
            let page = a & !0xfff;
            let upto = end.min(page + 4096);
            let (first, last) = ((a - page) as u16, (upto - page) as u16);
            match pages.iter_mut().find(|p| p.0 == page) {
                Some(p) => {
                    p.2 = p.2.min(first);
                    p.3 = p.3.max(last);
                }
                None => {
                    let pa = if page == va & !0xfff { l.page } else { second? };
                    pages.push((page, pa, first, last));
                }
            }
            a = upto;
        }
        Some(i)
    };
    let read32 = |va: u64| -> Option<u32> {
        let at = va.wrapping_add(delta);
        if at & 0xfff > 0xffc {
            return None;
        }
        let l = paging::walk_peek(&mode, mem, at, Access::Read, user).ok()?;
        mem.locate(l.page, 4096)?;
        let mut b = [0u8; 4];
        snap_read(&snaps, mem, l.page, (at & 0xfff) as usize, &mut b);
        Some(u32::from_le_bytes(b))
    };
    let mut read32m = read32;
    let leaves = |t: u64| {
        t != orig
            && (world
                .known
                .lock()
                .unwrap()
                .contains(&(key.cpl, t.wrapping_add(delta)))
                || t < orig
                || t - orig > 0x1_0000)
    };
    let found = unit::discover(
        orig,
        &more,
        &mut decode,
        &is_terminal,
        &leaves,
        &mut read32m,
    );
    drop(decode);
    let Some(mut unit) = found else {
        return Err((false, more));
    };
    let cpl = key.cpl;
    let mut callees: Vec<u64> = Vec::new();
    let mut calls: std::collections::HashSet<u64> = Default::default();
    for b in &unit.blocks {
        for i in &b.insns {
            use iced_x86::FlowControl as F;
            let fc = i.flow_control();
            if is_terminal(i) {
                continue;
            }
            if fc == F::Call {
                calls.insert(i.near_branch_target());
            }
            if fc == F::Call
                || (matches!(fc, F::UnconditionalBranch | F::ConditionalBranch)
                    && !unit.index.contains_key(&i.near_branch_target()))
            {
                callees.push(i.near_branch_target());
            }
        }
    }
    callees.sort_unstable();
    callees.dedup();
    let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
    for t in callees {
        let now = t.wrapping_add(delta);
        if let Ok(l) = paging::walk_peek(&mode, mem, now, Access::Execute, user) {
            let s = world.slot_of(
                Key {
                    pa: l.page | (t & 0xfff),
                    cpl,
                },
                now,
            );
            callee_slots.insert(t, s);
            if calls.contains(&t) && world.known.lock().unwrap().insert((cpl, now)) {
                known_new.push((cpl, now));
            }
        }
    }
    let mut slot_for = |t: u64| callee_slots.get(&t).copied();
    let mut op_index = |op: rt::Op| world.op_index(op);
    emit::settle_entries(&mut unit, &is_terminal);
    let mut table = unit
        .has_indirect_jump
        .then(|| emit::EntryTable::plan(&unit.entries, unit.lo));
    let mut gotos: Vec<u64> = Vec::new();
    if let Some((_, cells)) = table.as_mut() {
        use iced_x86::{Mnemonic, OpKind, Register};
        for b in &unit.blocks {
            let Some(i) = b.insns.last() else { continue };
            if i.mnemonic() != Mnemonic::Jmp
                || i.op0_kind() != OpKind::Memory
                || i.memory_base() != Register::None
                || i.memory_index() == Register::None
                || i.memory_index_scale() != 8
            {
                continue;
            }
            let t = i.memory_displacement64();
            if gotos.contains(&t) || gotos.len() >= 4 {
                continue;
            }
            let (mut a, end) = (t, t + 8 * 256);
            let mut whole = true;
            while a < end {
                let page = a & !0xfff;
                let upto = end.min(page + 4096);
                let (first, last) = ((a - page) as u16, (upto - page) as u16);
                match pages.iter_mut().find(|p| p.0 == page) {
                    Some(p) => {
                        p.2 = p.2.min(first);
                        p.3 = p.3.max(last);
                    }
                    None => match paging::walk_peek(
                        &mode,
                        mem,
                        page.wrapping_add(delta),
                        Access::Read,
                        user,
                    ) {
                        Ok(l) if mem.locate(l.page, 4096).is_some() => {
                            pages.push((page, l.page, first, last));
                        }
                        _ => whole = false,
                    },
                }
                a = upto;
            }
            if !whole {
                continue;
            }
            for k in 0..256u64 {
                let target = match (read32m(t + 8 * k), read32m(t + 8 * k + 4)) {
                    (Some(lo), Some(hi)) => ((hi as u64) << 32 | lo as u64).wrapping_sub(delta),
                    _ => u64::MAX,
                };
                cells.push((unit.entry_index(target).unwrap_or(u32::MAX), 0));
            }
            gotos.push(t);
        }
    }
    if cpl == 3 {
        if let (Some((t, cells)), Some(off)) =
            (table.as_mut(), emit::entries_off_plan(&unit, &is_terminal))
        {
            let hashed = t.mask as usize + 1;
            for (n, c) in cells.iter_mut().enumerate() {
                if n < hashed {
                    if c.0 != u32::MAX && off[c.1 as usize] {
                        c.1 |= 1 << 31;
                    }
                } else if c.0 != u32::MAX && off[c.0 as usize] {
                    c.0 |= 1 << 31;
                }
            }
        }
    }
    let out = emit::emit(
        &mut unit,
        &is_terminal,
        cpl == 3,
        slot,
        job.tbase,
        table.as_ref().map(|t| t.0),
        &gotos,
        &mut slot_for,
        &mut op_index,
        job.cbase,
    );
    if out.over || out.body.len() > 7_000_000 {
        return Err((true, more));
    }
    let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
    callees.sort_unstable();
    let (entries, lo, hi, insns) = (unit.entries.clone(), unit.lo, unit.hi, unit.insns as u32);
    // the bytes the unit was translated from, as read
    let code: Vec<Vec<u8>> = pages
        .iter()
        .map(|&(_, pa, first, last)| {
            let mut b = vec![0u8; (last - first) as usize];
            snap_read(&snaps, mem, pa, first as usize, &mut b);
            b
        })
        .collect();
    Ok((
        Prepared {
            slot,
            delta,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase: job.cbase,
            code: Vec::new(),
            _held: Held(world.clone(), Vec::new(), job.me),
        },
        code,
        more,
    ))
}
