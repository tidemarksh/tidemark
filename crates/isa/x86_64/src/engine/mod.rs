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
use crate::arch::ArchState;
use crate::arch::{Activity, rflags, seg};
use crate::effect::{Access, SysEffect};
use crate::flags::materialize;
use crate::paging::{self, PagingMode};
use crate::step::{Step, deliver_exception, deliver_interrupt, step};
use crate::sys::insn::is_sys_cached;
use crate::{LinearMem, WalkMem};
use host::{CodeHost, EXITED};
use iced_x86::Instruction;
use rt::{ATTN_CHECK, ATTN_STOP, Runtime, ctx};
pub use tm_engine::host;
use tm_engine_api::{Engine, Exit, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId, WriteObserver};

/// By default a unit is translated when its entry has been reached this many times. (Measured on the first Python
/// run, two runs each: 3 -> 40.2 / 40.4 s, 8 -> 41.4 / 40.6 s, 24 -> 42.7 / 42.4 s.)
pub const HOT: u32 = 64;
/// DIAGNOSTIC (2026-11-23): every so many turns of the dispatcher at which user code is about to run, each remembered
/// translation that is not of a global page is compared with the paging structures (0: never).
const AUDIT_EVERY: u64 = 0;
/// DIAGNOSTIC (2026-11-23): every so many turns of the dispatcher that run a unit, the unit's code in memory is
/// compared with what it was translated from (0: never). (With 8, 60 starts of Node at 4 processors had no crash
/// and no difference in 52 M units looked at; without, 4 to 6 of 60 starts crash.)
const CODE_AUDIT_EVERY: u64 = 0;
/// DIAGNOSTIC (2026-11-24): when user code is about to take a fault it does not take when all is well (a
/// general-protection fault, or a page fault in the first 64 KiB), what the guest's memory holds is written to the
/// engine's report: the objects the registers point at, the frames, the stack, the code of the callers and the
/// units that have code there. (How the cause of the crashes of the guest's node at 4 processors was found.)
const CRASH_DUMP: bool = false;
/// DIAGNOSTIC (2026-11-24): every block of translated code sets a byte when it runs, and the report says what share
/// of the translated guest instructions is in blocks that ever ran (how much of what the host compiles is never
/// used).
const COVER: bool = false;
/// TRIAL (2026-11-26): the heat (8 for an arrival by a call, 1 otherwise) from which another vCPU's recipe is taken
/// at an address this vCPU has no unit for (1: at the first arrival, as since 2026-11-23).
const TAKE_HEAT: u64 = 1;

/// TRIAL S1: a unit is warm at this fraction of the arrivals that make it translated.
const WARM_DIV: u32 = 2;

/// COUNT (2026-11-24): the parts of the dispatcher, for the samples of its time.
pub const PHASES: [&str; 10] = [
    "after an instruction of the reference, until the next turn",
    "the top of a turn: attention, writes others told of, translations that are ready",
    "interrupts: asking the machine, delivering",
    "going into translated code: taking note of code pages, writing the context block",
    "coming out of translated code: the state from the context block, an exception",
    "the reference: decoding the instruction",
    "the reference: running the instruction",
    "the effects of the instruction (flushes, epochs)",
    "finding what to run at the address: the entry, the count of arrivals, asking for a translation",
    "after the first stage",
];
/// TRIAL (2026-11-24): a translation leaves out the blocks that the first stage has never run (on any vCPU): the
/// unit leaves there for the reference and the first stage. (Counted: of the guest instructions translated, 45%
/// (Rust) to 71% (Node) are in blocks that never run; the host compiles them all.)
/// (2026-11-25: set at boot, so that both forms can be compared in one build; `set_cold_out`)
static COLD_OUT_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPLIT_MOST_N: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(SPLIT_MOST);
#[allow(non_snake_case)]
fn COLD_OUT() -> bool {
    COLD_OUT_ON.load(std::sync::atomic::Ordering::Relaxed)
}
/// Before the engine is made: the TRIAL `COLD_OUT` on, and units of up to `split_most` guest instructions split.
pub fn set_cold_out(on: bool, split_most: usize) {
    COLD_OUT_ON.store(on, std::sync::atomic::Ordering::Relaxed);
    SPLIT_MOST_N.store(split_most, std::sync::atomic::Ordering::Relaxed);
}
/// TRIAL (`COLD_OUT`): a unit is translated again after this many reports of entries into its second function (one
/// for every `emit::COLD_EVERY` entries), or one for every 2 KiB of its wasm if that is more; then after four times
/// as many, and so on.
const COLD_NEED: u32 = 16;
/// TRIAL (`COLD_OUT`): units of more guest instructions than this are not split.
const SPLIT_MOST: usize = 2000;

/// DIAGNOSTIC (2026-11-24): with one vCPU too, translated code reaches the context block through a variable, as it
/// does with several vCPUs (form A1 off): what the form for several vCPUs costs.
const DIAG_NO_CBASE: bool = false;

/// COUNT (2026-11-24): the visits to the first stage and the instructions it runs, by why the code at the address
/// of the visit has no translation to run (`why_first`). Off unless that is being looked at (a walk and some
/// lookups at each visit).
const COUNT_FIRST: bool = false;
pub const FIRST_WHY: [&str; 12] = [
    "the page is not mapped for execution",
    "inside a translated unit that is closed (too large to be translated again), at a place that is no entry",
    "inside a translated unit, at a place that is no entry (learned; the unit is translated again when enough have been)",
    "a unit begins here: its translation is under way",
    "a unit begins here: too large for the host",
    "a unit begins here with a recipe that cannot be taken here: a page of it is not mapped",
    "the same: for another reason (an entry is missing, a page is elsewhere, made for one block)",
    "the same: it can be taken (not taken yet)",
    "a unit begins here: no recipe yet (arrivals being counted)",
    "nothing begins here and no translated unit contains it (arrivals being counted)",
    "straight on after an instruction of the reference",
    "an entry of a unit of this vCPU that is not verified for the present mapping",
];
/// COUNT (2026-11-24): the targets of calls without a unit are counted and classified (a hash map and a walk at
/// each: off unless that is being looked at).
const COUNT_NO_UNIT: bool = false;

/// TRIAL C3 (count): places learned inside closed units.
pub static C3_CLOSED: AtomicU64 = AtomicU64::new(0);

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
    /// TRIAL (`COLD_OUT`): arrivals at blocks left out of the unit's translation since it was installed, and how
    /// many make it translated again (four times as many each time)
    cold_hits: u32,
    cold_need: u32,
    /// jump targets learned since the unit was last translated
    fresh_targets: u32,
    /// the keys under which the unit's entries are registered
    entry_keys: Vec<Key>,
    /// guest instructions and bytes of wasm of the current translation
    insns: u32,
    wasm: u32,
    /// the hash of the installed module's bytes
    hash: u64,
    /// DIAGNOSTIC: a hash of the code bytes the installed translation was made from (`code_hash_of`)
    code_hash: u64,
    /// the recipe the translation was made from
    version: u32,
    /// this vCPU's table of entries by address: (offset, cells it has room for)
    table: (u64, u64),
}

/// Writes made to guest RAM by others (devices, the reference meaning), noted until the dispatcher looks.
#[derive(Default)]
struct Written(Mutex<Vec<(u64, u64)>>, std::sync::atomic::AtomicBool);

/// The longest a list of noted writes has been (for the report).
static LONGEST_NOTED: AtomicU64 = AtomicU64::new(0);

impl Written {
    /// Note a write. A processor that is halted does not look at its list; so that the list stays small however
    /// long that lasts, a list that has grown long is rewritten as the pages written, each once.
    fn note(&self, addr: u64, len: u64) {
        let mut list = self.0.lock().unwrap();
        list.push((addr, len));
        let n = list.len();
        if n >= 4096 && n.is_power_of_two() {
            LONGEST_NOTED.fetch_max(n as u64, Ordering::Relaxed);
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
    /// TRIAL S1: modules built, their bytes, and units taken along by another's translation
    pub modules: u64,
    pub module_bytes: u64,
    pub followers: u64,
    /// TRIAL form U1: jobs asked of the thread that translates, units in them, units it could not translate,
    /// modules it could not hand to the threads that compile ahead
    pub offthread: [u64; 4],
    /// TRIAL S2: modules handed to the compiling thread; units found translated another way when their module was
    /// reported; units whose code had changed by then; first-stage instructions run while a module was pending
    pub deferred: u64,
    pub late: u64,
    pub stale: u64,
    pub wait_insns: u64,
    pub wait_turns: u64,
    pub longest_queue: u64,
    pub untranslatable: u64,
    pub invalidated: u64,
    pub reverified: u64,
    /// guest instructions translated (counting again what was translated again)
    pub guest_insns: u64,
    pub retranslated: u64,
    /// translations made the way another vCPU had made them (the same bytes: compiled once by the host)
    pub adopted: u64,
    /// translations made again only because another vCPU had made a newer recipe
    pub followed: u64,
    /// translations made while the function's code was mapped elsewhere than when its unit was made: how many,
    /// their guest instructions, their bytes of wasm
    pub moved: [u64; 3],
    /// bytes of translated function bodies by what they are for (`emit::CATS`)
    pub cat_bytes: [u64; emit::CATS.len()],
    /// translations of more than 256 KiB of wasm: (entries into translated code so far, function, KiB)
    pub big: Vec<(u64, u64, u32)>,
    /// why translated code came back to the dispatcher (indexed by `rt::why`)
    pub back: [u64; rt::why::COUNT],
    /// of the entries, how many were made on the dispatcher's short path (the next entry found without leaving the
    /// context block)
    pub chained: u64,
    /// turns of the dispatcher's loop, and times the remembered translations were all forgotten
    pub turns: u64,
    pub flushes: u64,
    /// the instructions the reference ran for translated code, by mnemonic
    pub stepped: HashMap<iced_x86::Mnemonic, u64>,
    /// COUNT (2026-11-24): the same by form and privilege level, with the text of one of them
    pub stepped_forms: HashMap<(iced_x86::Code, u8), (u64, String)>,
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
    /// what the vCPU's thread is doing (for the report of a wait that does not end): 0 the dispatcher, 1 translated
    /// code, 2 a memory access in the runtime, 3 translating, 4 the first stage
    state: Arc<Apart>,
    /// COUNT (2026-11-24): while the state is 0, the part of the dispatcher the thread is in (see `PHASES`)
    phase: Arc<Apart>,
    /// where in the first stage the thread is (for the same report): 0 not inside a step; top byte 1 the reference
    /// runs an instruction (then: the mnemonic's number, the low 40 bits of RIP), 2 decoded records are run, 3 a
    /// block is decoded, 4 the page of RIP is looked up
    at: Arc<Apart>,
}

/// What the vCPUs of one engine share.
pub struct World {
    space: Arc<dyn host::Space>,
    /// TRIAL S2: the block the thread that compiles ahead gives the units it calls: its attention word is set, so
    /// every unit returns at once
    compile_ctx: std::sync::OnceLock<u64>,
    /// TRIAL E2: the glue's modules in the store: (slot, where, bytes)
    glue: Mutex<Vec<(u32, u64, u64)>>,
    /// the next free offset of the arena
    next: Mutex<u64>,
    /// the store of built modules: the next free offset, and the freed places by their size
    store: Mutex<(u64, HashMap<u64, Vec<u64>>)>,
    /// bytes of the arena given to the vCPUs' blocks and to tables of entries
    arena_used: [AtomicU64; 2],
    /// DIAGNOSTIC (`COVER`): the translations with marks: where the marks are, user code, guest instructions per block
    cover: Mutex<Vec<(u64, bool, Vec<u16>)>>,
    /// per physical page: some vCPU has translated code from it, or is translating code from it
    code: Vec<AtomicU32>,
    /// TRIAL (`COLD_OUT`): a bit per 16 bytes of guest RAM: the first stage has run code there
    ran: Vec<AtomicU64>,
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
    /// COUNT (2026-11-23): by a hash of the code bytes of each unit's first recipe, how many units had those bytes;
    /// and of the first recipes whose bytes another unit had before (the same code at another physical place, or
    /// written again): (recipes, guest instructions, bytes of wasm).
    same_code: Mutex<(HashMap<u64, u32>, [u64; 3])>,
    /// COUNT: items of jobs not translated because the unit had got a recipe while the job waited
    jobs_skipped: AtomicU64,
    /// by slot: what names the unit, and the linear address its code was first seen at
    slot_info: Mutex<Vec<(Key, u64)>>,
    /// the state samples summed over the processors, every so many looks: (looks so far, counts by state)
    series: Mutex<(u64, Vec<[u64; 6]>)>,
    /// by slot: how many recipes the unit has had. A vCPU whose translation is of an older recipe translates the
    /// unit again when it next comes to it, so that all vCPUs come to hold the same code.
    versions: Vec<AtomicU32>,
    /// COUNT (2026-11-23): why each recipe was made, as (recipes, guest instructions, bytes of wasm): the unit's
    /// first; one more because the maker had learned entries the last recipe lacks; one more with the same
    /// entries; one after the unit's recipe had been taken away. And the bytes by which recipe of its unit it is
    /// (1st, 2nd, 3rd-4th, 5th-8th, 9th-16th, later).
    made_why: Mutex<([[u64; 3]; 4], [u64; 6])>,
    /// What each processor's thread was doing when the thread that looks at the devices looked (about once a
    /// millisecond), as counts by `Peer::state`: 0 the dispatcher (and the reference, and installing modules),
    /// 1 translated code (with what it calls), 2 unused, 3 translating, 4 the first stage, 5 halted or stopped
    /// (and the scheduler). Costs the processors nothing: they write the word anyway.
    samples: Mutex<Vec<[u64; 6]>>,
    /// COUNT (2026-11-24): the samples taken in the dispatcher (state 0), by its part
    phases: Mutex<Vec<[u64; PHASES.len()]>>,
    /// what the vCPUs have handed the host to compile: hashes of the modules' bytes, and (modules, bytes) in all
    /// and counting equal bytes once
    handed: Mutex<(std::collections::HashSet<u64>, [u64; 4])>,
    /// the modules installed now, by the hash of their bytes: (how many vCPUs have it, bytes)
    alive: Mutex<HashMap<u64, (u32, u32)>>,
    /// TRIAL form U1: translations asked of the thread that translates, and what it made (for the vCPU that asked);
    /// whether that thread runs; the functions known to be functions (as `WarmVcpu::known_fn`, for that thread)
    jobs: Mutex<std::collections::VecDeque<Job>>,
    jobs_cv: std::sync::Condvar,
    done: Mutex<Vec<DoneJob>>,
    done_n: AtomicU32,
    offthread: std::sync::atomic::AtomicBool,
    known: Mutex<std::collections::BTreeSet<(u8, u64)>>,
}

/// TRIAL form U1: a unit to translate: its slot, key, original entry, where its code is now, the entries learned.
struct Item {
    slot: u32,
    key: Key,
    orig: u64,
    delta: u64,
    more: Vec<u64>,
    /// TRIAL (`COLD_OUT`): translate although the unit has a recipe with these entries (blocks left out of it have
    /// been arrived at often enough)
    again: bool,
}

/// TRIAL form U1: units to translate into one module, with what the translation reads: the vCPU's state as it was
/// when asked (its paging mode), the RAM, the block written into the code, the table's base.
struct Job {
    me: usize,
    items: Vec<Item>,
    st: ArchState,
    mem: PhysMem,
    cbase: u64,
    tbase: u32,
}

/// TRIAL form U1: what the thread that translates made of a job: the module (handed to the threads that compile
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
    cat_bytes: [u64; emit::CATS.len()],
    slots: Vec<u32>,
}

/// TRIAL S1: a built module in the store (the functions of one or more units), held by the recipes of its units.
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

/// TRIAL S1: a unit translated but not yet in a module.
struct Prepared {
    slot: u32,
    delta: u64,
    orig: u64,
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
    /// TRIAL (`COLD_OUT`): the unit's second function (the blocks left out of the first) and its table slot
    cold: Option<(u32, emit::Emitted)>,
    /// the bytes of the code (and jump tables) on each of `pages`, as the translation read them (a translation made
    /// by the vCPU itself; the thread that translates hands its copy over separately)
    code: Vec<Vec<u8>>,
    _held: Held,
}

/// TRIAL S2: a module handed to the thread that compiles ahead, not installed yet: the word that thread sets,
/// where the module is, the count of first-stage instructions when it was handed over, and its units (slot, recipe,
/// where the code was mapped).
struct PendingModule {
    flag: u64,
    at: u64,
    len: u64,
    handed: u64,
    handed_turn: u64,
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
    /// (TRIAL S1: the module holds the functions of several units; this unit's is `f<index>`, of `size` bytes)
    module: Arc<Stored>,
    index: u32,
    /// TRIAL (`COLD_OUT`): the table slot and the function index of the unit's second function, if it has one
    cold: Option<(u32, u32)>,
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

    /// Zeroed bytes in the linear memory: their offset.
    /// COUNT: a unit's first recipe was made from these code bytes.
    fn count_same(&self, version: u32, code: &[Vec<u8>], insns: u64, size: u64) {
        if version != 1 {
            return;
        }
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for part in code {
            h = (h ^ part.len() as u64).wrapping_mul(0x0000_0100_0000_01b3);
            for b in part {
                h = (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        let mut same = self.same_code.lock().unwrap();
        let n = same.0.entry(h).or_insert(0);
        *n += 1;
        if *n > 1 {
            same.1[0] += 1;
            same.1[1] += insns;
            same.1[2] += size;
        }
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

    /// COUNT: a recipe of `version` for a unit was made (`last`: the entries of the recipe it replaces, if the unit
    /// has one now).
    fn count_made(&self, version: u32, last: Option<&[u64]>, more: &[u64], insns: u64, size: u64) {
        let why = match last {
            None if version == 1 => 0,
            None => 3,
            Some(l) if more.iter().any(|a| !l.contains(a)) => 1,
            Some(_) => 2,
        };
        let rank = match version {
            1 => 0,
            2 => 1,
            3..=4 => 2,
            5..=8 => 3,
            9..=16 => 4,
            _ => 5,
        };
        let mut m = self.made_why.lock().unwrap();
        m.0[why][0] += 1;
        m.0[why][1] += insns;
        m.0[why][2] += size;
        m.1[rank] += size;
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

    /// TRIAL (`COLD_OUT`): the first stage has decoded, to run it, the code in `len` bytes from physical `pa`.
    fn mark_ran(&self, pa: u64, len: u64) {
        for cell in (pa >> 4)..=((pa + len.max(1) - 1) >> 4) {
            if let Some(w) = self.ran.get((cell >> 6) as usize) {
                let bit = 1u64 << (cell & 63);
                if w.load(Ordering::Relaxed) & bit == 0 {
                    w.fetch_or(bit, Ordering::Relaxed);
                }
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
                    let all: Vec<(u64, u64, String)> = self
                        .peers
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|p| {
                            (
                                p.state.load(Ordering::SeqCst),
                                p.seen.load(Ordering::SeqCst),
                                format!("{:#x}", p.at.load(Ordering::SeqCst)),
                            )
                        })
                        .collect();
                    panic!(
                        "processor {me} has waited for processor {k} to take note of generation {g} without end; (state, seen, where in the first stage) of every processor: {all:?}"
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
    /// Note what every processor's thread is doing now (to be called regularly by another thread).
    pub fn sample(&self) {
        let Some(w) = self.world.get() else { return };
        let Ok(peers) = w.peers.try_lock() else {
            return;
        };
        let mut samples = w.samples.lock().unwrap();
        if samples.len() < peers.len() {
            samples.resize(peers.len(), [0; 6]);
        }
        let mut phases = w.phases.lock().unwrap();
        if phases.len() < peers.len() {
            phases.resize(peers.len(), [0; PHASES.len()]);
        }
        for (k, p) in peers.iter().enumerate() {
            let state = (p.state.load(Ordering::Relaxed) as usize).min(5);
            samples[k][state] += 1;
            if state == 0 {
                phases[k][(p.phase.load(Ordering::Relaxed) as usize).min(PHASES.len() - 1)] += 1;
            }
        }
        drop(phases);
        // (every 5000 looks, about 5 s: the sums so far)
        let mut series = w.series.lock().unwrap();
        series.0 += 1;
        if series.0 % 5000 == 0 {
            let mut sum = [0u64; 6];
            for row in samples.iter() {
                for (a, b) in sum.iter_mut().zip(row) {
                    *a += b;
                }
            }
            series.1.push(sum);
        }
    }

    /// The state samples over time (see `World::series`), and how many looks there were, with the clock time `ns`
    /// of the caller: one line of text.
    pub fn series(&self, ns: f64) -> String {
        let Some(w) = self.world.get() else {
            return String::new();
        };
        let s = w.series.lock().unwrap();
        format!(
            "SERIES of the state samples: {} looks in {:.1} s, the sums over the processors every 5000 looks, by state [dispatcher, translated, runtime, translating, first stage, halted]: {}",
            s.0,
            ns / 1e9,
            s.1.iter()
                .map(|r| format!("{} {} {} {} {} {}", r[0], r[1], r[2], r[3], r[4], r[5]))
                .collect::<Vec<_>>()
                .join(" | ")
        )
    }

    /// Tell the engine how many processors the machine has (before the first is made).
    pub fn set_cpus(&self, cpus: usize) {
        self.cpus.store(cpus, Ordering::Relaxed);
    }

    /// What the engine's shared structures hold now (for the report).
    /// What the engine's shared structures hold now.
    pub fn holdings(&self) -> String {
        self.world
            .get()
            .map_or(String::new(), |w| Self::holdings_of(w))
    }
    fn holdings_of(w: &World) -> String {
        let recipes = w.recipes.lock().unwrap();
        let (mut entries, mut cells, mut pages, mut more, mut callees) =
            (0usize, 0usize, 0usize, 0usize, 0usize);
        for r in recipes.values() {
            entries += r.entries.capacity();
            cells += r.table.as_ref().map_or(0, |t| t.1.capacity());
            pages += r.pages.capacity();
            more += r.more.capacity();
            callees += r.callees.capacity();
        }
        let noted: Vec<usize> = w
            .peers
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.written.0.lock().unwrap().capacity())
            .collect();
        let store = w.store.lock().unwrap();
        let made = *w.made_why.lock().unwrap();
        // COUNT: the recipes' share of the heap
        let recipe_bytes: usize = recipes
            .values()
            .map(|r| {
                r.entries.capacity() * 8
                    + r.table.as_ref().map_or(0, |t| t.1.capacity() * 8)
                    + r.pages.capacity() * 24
                    + r.more.capacity() * 8
                    + r.callees.capacity() * 16
                    + r.code.iter().map(|c| c.capacity() + 24).sum::<usize>()
                    + 200
            })
            .sum();
        // (one lock at a time: two guards of the same lock in one expression wait for each other for ever)
        let known_n = w.known.lock().unwrap().len();
        let same_code = {
            let s = w.same_code.lock().unwrap();
            (s.0.len(), s.1)
        };
        let mut hist = [0u64; 6];
        for v in &w.versions {
            match v.load(Ordering::Relaxed) {
                0 => {}
                1 => hist[0] += 1,
                2 => hist[1] += 1,
                3..=4 => hist[2] += 1,
                5..=8 => hist[3] += 1,
                9..=16 => hist[4] += 1,
                _ => hist[5] += 1,
            }
        }
        format!(
            "COUNT items of jobs skipped because the unit had got a recipe meanwhile: {}; COUNT first recipes of units whose code bytes another unit had before (recipes, guest instructions, bytes) {:?}, of {} different codes; HEAP shared, MB: recipes {:.1}, known functions ({}) {:.1}, versions {:.1}; COUNT recipes made (recipes, guest instructions, bytes): the unit's first {:?}, more entries {:?}, same entries {:?}, after removal {:?}; bytes by the recipe's number for its unit (1, 2, 3-4, 5-8, 9-16, more) {:?}; units by their number of recipes (same classes) {:?}; slots {}, recipes {} (entries {}, table cells {}, pages {}, learned {}, callees {}), code pages logged {}, noted writes per processor {:?} (longest {}), store: next {} MB, freed sizes {} with {} places, handed {}, alive {}, arena next {} MB",
            w.jobs_skipped.load(Ordering::Relaxed),
            same_code.1,
            same_code.0,
            recipe_bytes as f64 / 1048576.0,
            known_n,
            known_n as f64 * 24.0 / 1048576.0,
            w.versions.len() as f64 * 4.0 / 1048576.0,
            made.0[0],
            made.0[1],
            made.0[2],
            made.0[3],
            made.1,
            hist,
            w.slots.lock().unwrap().len(),
            recipes.len(),
            entries,
            cells,
            pages,
            more,
            callees,
            w.code_log.lock().unwrap().len(),
            noted,
            LONGEST_NOTED.load(Ordering::Relaxed),
            store.0 >> 20,
            store.1.len(),
            store.1.values().map(|v| v.len()).sum::<usize>(),
            w.handed.lock().unwrap().0.len(),
            w.alive.lock().unwrap().len(),
            *w.next.lock().unwrap() >> 20
        )
    }
    /// `make_space(ram_bytes)` creates the linear memory (with room for the RAM and the engine's data). A unit is
    /// translated when its entry has been reached `hot` times.
    /// TRIAL form U1: translate what the vCPUs ask, on the calling thread, for ever (a thread of its own).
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
            cover: Default::default(),
            code: (0..top.div_ceil(4096)).map(|_| AtomicU32::new(0)).collect(),
            ran: (0..if COLD_OUT() { top.div_ceil(16 * 64) } else { 0 })
                .map(|_| AtomicU64::new(0))
                .collect(),
            generation: AtomicU64::new(0),
            code_log: Mutex::new(Vec::new()),
            peers: Mutex::new(Vec::new()),
            slots: Mutex::new(HashMap::new()),
            ops: Default::default(),
            recipes: Mutex::new(HashMap::new()),
            entry_slots: Default::default(),
            same_code: Default::default(),
            jobs_skipped: AtomicU64::new(0),
            slot_info: Default::default(),
            series: Default::default(),
            versions: (0..rt::MAX_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            made_why: Default::default(),
            samples: Default::default(),
            phases: Default::default(),
            handed: Default::default(),
            alive: Default::default(),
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
        // TRIAL E2: the glue goes into every vCPU's table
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
        let doing = Arc::new(Apart(AtomicU64::new(0)));
        let phase = Arc::new(Apart(AtomicU64::new(0)));
        let at = Arc::new(Apart(AtomicU64::new(0)));
        let me = {
            let mut peers = world.peers.lock().unwrap();
            peers.push(Peer {
                written: written.clone(),
                attn: Attn(base.wrapping_add((ctx_at + ctx::ATTN) as usize) as *const AtomicU32),
                seen: seen.clone(),
                state: doing.clone(),
                phase: phase.clone(),
                at: at.clone(),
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
            slow_accesses: 0,
            op_counts: Vec::new(),
            miss_cross: 0,
            miss_code: 0,
            miss_device: 0,
            miss_fill: 0,
            miss_conflict: 0,
            miss_upgrade: 0,
            tlb: [tlb_at, tlb_at + rt::TLB_BYTES],
            calls: [calls_at, calls_at + rt::CALLS_BYTES],
            tbase: host.table_base(),
            tlb_mode: None,
            device_accesses: [0; 2],
            tlb_used: [Vec::new(), Vec::new()],
            tlb_used_global: [Vec::new(), Vec::new()],
            tlb_wrote: [
                vec![0u64; world.code.len().div_ceil(64)],
                vec![0u64; world.code.len().div_ceil(64)],
            ],
            fill_moved: 0,
            gc_written: Vec::new(),
            flag_calls: [0; 12],
            last_leaf: None,
            fill_reused: 0,
            tlb_2m: [false; 2],
            tlb_1g: [Vec::new(), Vec::new()],
            ended_large: [0; 2],
            state: doing.clone(),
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
            foreign: Default::default(),
            foreign_va: Default::default(),
            foreign_hit: false,
            foreign_skip: u64::MAX,
            gc_hot: 0,
            gc_wants: Vec::new(),
            gc_poll: false,
            id,
            hot,
            host,
            world,
            me,
            written,
            seen,
            state: doing.clone(),
            phase,
            at,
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
            why_built: [0; 5],
            epoch_moved: [0; 4],
            interrupts: 0,
            audit_counts: [0; 4],
            crash_dump: Vec::new(),
            short_end: [0; 6],
            short_looked: 0,
            first_why: [[0; 2]; FIRST_WHY.len()],
            cold_counts: [0; 3],
            no_unit: HashMap::new(),
            no_unit_why: [0; 10],
            no_unit_pages: [0; 4],
            audit_log: Vec::new(),
            audit_open: HashMap::new(),
            audit_hist: [[0; 4]; 3],
            code_audit_counts: [0; 3],
            code_audit_log: Vec::new(),
            code_at: [vec![0; 1024], vec![0; 1024]],
            code_at_2m: [vec![0; 1024], vec![0; 1024]],
            code_on_1g: [false; 2],
            kernel_nonglobal: Vec::new(),
            kernel_nonglobal_n: 0,
            taken_early: [0; 2],
            verified_again: [0; 2],
            verified_short: 0,
            built_slots: HashMap::new(),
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
    /// (2026-11-25, for engine-gc, which runs on this vCPU) entries (physical address, privilege level) of code that
    /// the other engine runs: the first stage and the dispatcher stop there and `run` returns with `foreign_hit`
    pub foreign: std::collections::HashSet<(u64, u8), std::hash::BuildHasherDefault<Mix>>,
    /// (engine-gc) the linear addresses of those entries, as translated (a cheap first look before the walk)
    pub foreign_va: std::collections::HashSet<(u64, u8), std::hash::BuildHasherDefault<Mix>>,
    pub foreign_hit: bool,
    /// (engine-gc) an address whose foreign entry is passed once (the other engine's unit made no progress there)
    pub foreign_skip: u64,
    /// (engine-gc) arrivals at an address after which the other engine wants to translate it (0: never), the
    /// addresses (physical, privilege level, linear) that got there, and whether `run` should return to hand them over
    pub gc_hot: u32,
    pub gc_wants: Vec<(u64, u8, u64)>,
    pub gc_poll: bool,
    id: VcpuId,
    hot: u32,
    /// compiles and calls this vCPU's translated code (it belongs to the vCPU's thread)
    host: Box<dyn CodeHost>,
    world: Arc<World>,
    me: usize,
    /// writes to guest RAM by others, until the dispatcher looks
    written: Arc<Written>,
    seen: Arc<Apart>,
    at: Arc<Apart>,
    state: Arc<Apart>,
    phase: Arc<Apart>,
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
    /// TRIAL C1: the first stage as an interpreter of decoded instructions
    interp: blocks::Interp,
    /// COUNT (2026-11-23): why `build` made a translation of its own: no recipe; the recipe is for another vCPU's
    /// block; the recipe lacks entries this vCPU learned; a page of the recipe's code is not mapped here; a page
    /// is mapped to other memory. And, by slot, how often, with the last such page.
    why_built: [u64; 5],
    /// COUNT (2026-11-23): times the mapping epoch was moved on, by cause: a write of CR3, a flush of everything, a
    /// flush of one page (of those: of a kernel address); and verifications again of kernel units, of user units.
    epoch_moved: [u64; 4],
    /// interrupts delivered
    interrupts: u64,
    /// DIAGNOSTIC (`AUDIT_EVERY`): the audit's counts [audits, entries looked at, found different from the paging
    /// structures, of those still so after 2 interrupts or 50 ms]; the reports
    audit_counts: [u64; 4],
    audit_log: Vec<String>,
    /// DIAGNOSTIC (`CRASH_DUMP`): what the guest's memory held when user code was about to take a fault it does not
    /// take when all is well
    crash_dump: Vec<String>,
    /// COUNT (2026-11-24): entries the short path looked up itself
    short_looked: u64,
    /// TRIAL (`COLD_OUT`): arrivals at left-out blocks, units asked to be translated again for them, newer recipes
    /// taken instead
    cold_counts: [u64; 3],
    /// COUNT (`COUNT_FIRST`): per reason, visits to the first stage and instructions it ran
    first_why: [[u64; 2]; FIRST_WHY.len()],
    /// COUNT (2026-11-24): the targets of calls that had no unit, with how often
    no_unit: HashMap<u64, u64>,
    /// COUNT (2026-11-24): the same arrivals by what stands in the way of a unit there (`why_no_unit`), and for the
    /// recipes that lack a mapped page: [arrivals, pages of the recipes, of those not mapped, arrivals at which the
    /// page of the target itself was among them]
    no_unit_why: [u64; 10],
    no_unit_pages: [u64; 4],
    /// COUNT (2026-11-24): why the short path ended: [the reason for coming back is not one it takes, attention or an
    /// exception or a step is asked for, the place in the table of recent entries is empty, it holds another
    /// address, the unit there was translated again, the unit is not verified here]
    short_end: [u64; 6],
    /// DIAGNOSTIC (second form): the entries found different and not yet gone ((table, index) -> (page, delta,
    /// interrupts then, turns then, clock then, reported)); and how those that are gone ended, by the interrupts
    /// delivered meanwhile (0, 1, 2 or more) and the time they lasted (under 1 ms, 10 ms, 100 ms, longer)
    audit_open: HashMap<(u8, u32), (u64, u64, u64, u64, u64, bool)>,
    audit_hist: [[u64; 4]; 3],
    /// DIAGNOSTIC (`CODE_AUDIT_EVERY`): units about to run whose code was compared with what they were translated
    /// from: [looked at, the bytes differ and a write is waiting to be looked at, the bytes differ and none is]; the
    /// first of those that differ
    code_audit_counts: [u64; 3],
    code_audit_log: Vec<String>,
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
    /// how many kernel units were ever found on a page that is not global
    kernel_nonglobal_n: u64,
    /// COUNT: recipes taken at the first arrival at one of their entries: [taken but not run at once, run at once]
    taken_early: [u64; 2],
    verified_again: [u64; 2],
    /// COUNT: of those, in the short path (without a turn of the dispatcher)
    verified_short: u64,
    built_slots: HashMap<u32, (u32, String)>,
    /// how often the entries of translated units have changed
    xl_count: u32,
    /// what the next arrival counted by the dispatcher stands for (arrivals the first stage did not report)
    heat_weight: u32,
    /// units whose translation was too large for the host to compile
    too_big: std::collections::HashSet<u32>,
    /// TRIAL S1: units that have become warm (key, where seen), newest last
    warm_q: Vec<(Key, u64)>,
    /// TRIAL S2: modules handed to the thread that compiles ahead
    pending: Vec<PendingModule>,
    /// TRIAL form U1: slots asked of the thread that translates, not reported yet
    inflight: std::collections::HashSet<u32>,
    /// TRIAL form U2: slots translated again on that thread, whose present translation runs until the new one is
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
                    self.kernel_nonglobal_n += 1;
                }
                self.note_large(kernel, at, l.map_or(u64::MAX, |l| l.size));
            }
        }
    }
    /// COUNT (`emit::REGION_COUNT`): this vCPU's guest instructions run in translated code, per unit (its entry's
    /// linear address when translated, privilege level, count), the 400 largest, and the total.
    fn region_report(&self) -> String {
        if !emit::REGION_COUNT {
            return String::new();
        }
        let mut v: Vec<(u64, u64, u8)> = self
            .units
            .iter()
            .flatten()
            .filter(|u| u.cell != 0)
            .map(|u| (unsafe { *self.cell64(u.cell + 24) }, u.orig, u.key.cpl))
            .filter(|e| e.0 > 0)
            .collect();
        let total: u64 = v.iter().map(|e| e.0).sum();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        let top: Vec<String> = v
            .iter()
            .take(400)
            .map(|(n, a, c)| format!("{a:x}:{c}:{n}"))
            .collect();
        format!(
            "COUNT REGION guest instructions in translated code: total {total}, units {}, by unit (entry:cpl:count) [{}]; ",
            v.len(),
            top.join(" ")
        )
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

    /// COUNT (2026-11-24): a call arrived at `rip`, where this vCPU has no unit. What stands in the way: 0 the page
    /// is not mapped for execution; 1 no vCPU has a unit that begins there; 2 the unit is too large for the host;
    /// 3 its translation is under way; 4 it has no recipe yet (its arrivals are being counted); and with a recipe
    /// some vCPU made: 5 made for one vCPU's block; 6 it lacks an entry this vCPU has learned; 7 a page of it is
    /// not mapped here; 8 a page of it is mapped to something else here; 9 nothing (it can be taken).
    fn why_no_unit(&mut self, rip: u64) -> usize {
        let Some(key) = self.key_at(rip) else {
            return 0;
        };
        let Some((slot, orig)) = self.world.slots.lock().unwrap().get(&key).copied() else {
            return 1;
        };
        let Some(r) = self.world.recipes.lock().unwrap().get(&slot).cloned() else {
            return if self.too_big.contains(&slot) {
                2
            } else if self.inflight.contains(&slot)
                || self
                    .pending
                    .iter()
                    .any(|p| p.units.iter().any(|x| x.0 == slot))
            {
                3
            } else {
                4
            };
        };
        if !(r.cbase == 0 || r.cbase == self.rt.ctx) {
            return 5;
        }
        if self
            .units
            .get(slot as usize)
            .and_then(|u| u.as_ref())
            .is_some_and(|u| !u.jump_targets.iter().all(|a| r.more.contains(a)))
        {
            return 6;
        }
        let delta = rip.wrapping_sub(orig);
        let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
        let (mut unmapped, mut elsewhere, mut own) = (0u64, 0u64, false);
        for &(va, pa, _, _) in &r.pages {
            if self.page_is_at(va, pa, delta) {
                continue;
            }
            match paging::walk_peek(
                &mode,
                &self.rt.mem,
                va.wrapping_add(delta),
                Access::Read,
                user,
            ) {
                Ok(_) => elsewhere += 1,
                Err(_) => {
                    unmapped += 1;
                    own |= va == orig & !0xfff;
                }
            }
        }
        if elsewhere > 0 {
            8
        } else if unmapped > 0 {
            self.no_unit_pages[0] += 1;
            self.no_unit_pages[1] += r.pages.len() as u64;
            self.no_unit_pages[2] += unmapped;
            self.no_unit_pages[3] += own as u64;
            7
        } else {
            9
        }
    }

    /// COUNT (`COUNT_FIRST`): the first stage is about to run the code at `rip`: why is there no translation to run
    /// (an index into `FIRST_WHY`)?
    fn why_first(&mut self, rip: u64, straight: bool) -> usize {
        if straight {
            return 10;
        }
        let Some(key) = self.key_at(rip) else {
            return 0;
        };
        if self.entry_of.contains_key(&key) {
            return 11;
        }
        if let Some((slot, orig)) = self.world.slots.lock().unwrap().get(&key).copied() {
            if self.too_big.contains(&slot) {
                return 4;
            }
            if self.inflight.contains(&slot)
                || self
                    .pending
                    .iter()
                    .any(|p| p.units.iter().any(|x| x.0 == slot))
            {
                return 3;
            }
            let Some(r) = self.world.recipes.lock().unwrap().get(&slot).cloned() else {
                return 8;
            };
            let own_ok = self
                .units
                .get(slot as usize)
                .and_then(|u| u.as_ref())
                .is_none_or(|u| u.jump_targets.iter().all(|a| r.more.contains(a)));
            if !(r.cbase == 0 || r.cbase == self.rt.ctx) || !own_ok {
                return 6;
            }
            let delta = rip.wrapping_sub(orig);
            let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
            let (mut unmapped, mut elsewhere) = (false, false);
            for &(va, pa, _, _) in &r.pages {
                if self.page_is_at(va, pa, delta) {
                    continue;
                }
                match paging::walk_peek(
                    &mode,
                    &self.rt.mem,
                    va.wrapping_add(delta),
                    Access::Read,
                    user,
                ) {
                    Ok(_) => elsewhere = true,
                    Err(_) => unmapped = true,
                }
            }
            return if elsewhere {
                6
            } else if unmapped {
                5
            } else {
                7
            };
        }
        // inside a translated unit of this vCPU (the nearest function known below, as the dispatcher looks)?
        let cpl = key.cpl;
        if let Some((_, f)) = self
            .known_fn
            .range((cpl, rip.saturating_sub(0x1_0000))..=(cpl, rip))
            .next_back()
            .copied()
        {
            if let Some(fslot) = self.key_at(f).and_then(|k| self.by_key.get(&k).copied()) {
                let u = self.units[fslot as usize].as_ref().unwrap();
                let inside = rip.wrapping_sub(f.wrapping_sub(u.orig));
                if u.translated && (u.lo..u.hi).contains(&inside) {
                    return if u.wasm > 256 << 10 { 1 } else { 2 };
                }
            }
        }
        9
    }

    /// (for a report) The key of the code at `va` under the present mapping, and the slot this vCPU has for it.
    fn by_va_now(&self, va: u64) -> Option<(Key, Option<u32>)> {
        let st = &self.rt.st;
        let l = paging::walk_peek(
            &PagingMode::of(st),
            &self.rt.mem,
            va,
            Access::Read,
            st.cpl() == 3,
        )
        .ok()?;
        let key = Key {
            pa: l.page | (va & 0xfff),
            cpl: st.cpl(),
        };
        Some((key, self.by_key.get(&key).copied()))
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
            cold_hits: 0,
            cold_need: COLD_NEED,
            code_hash: 0,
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
            hash: 0,
            version: 0,
            table: (0, 0),
        }));
        self.by_key.insert(key, slot);
        slot
    }

    /// The context block from the architectural state, before translated code runs.
    /// (engine-gc) the architectural state into the context block, and back; where the block is; the key at an
    /// address; this vCPU's code host
    pub fn gc_to_ctx(&mut self) {
        self.to_ctx()
    }
    pub fn gc_from_ctx(&mut self) {
        self.from_ctx()
    }
    pub fn gc_ctx(&self) -> u64 {
        self.rt.ctx
    }
    /// (engine-gc) whether something asks for this vCPU's attention (an interrupt, a stop, a write told)
    pub fn gc_attention(&self) -> bool {
        self.attention().load(Ordering::Relaxed) != 0 || self.written.1.load(Ordering::Relaxed)
    }
    pub fn gc_key(&self, va: u64) -> Option<(u64, u8)> {
        self.key_at(va).map(|k| (k.pa, k.cpl))
    }
    pub fn gc_host(&mut self) -> &mut dyn CodeHost {
        &mut *self.host
    }
    pub fn gc_state(&mut self) -> &mut ArchState {
        &mut self.rt.st
    }
    /// (engine-gc) a table slot for its unit at (physical address, privilege level), apart from engine-warm's own
    pub fn gc_slot(&self, pa: u64, cpl: u8, va: u64) -> u32 {
        self.world
            .slot_of(
                Key {
                    pa,
                    cpl: cpl | 0x80,
                },
                va,
            )
            .0
    }
    /// (engine-gc) mark a physical page as holding translated code (writes to it are seen), and its generation
    pub fn gc_protect(&self, page: u64) -> u32 {
        self.world.protect(self.me, page);
        self.gc_code_gen(page)
    }
    /// (engine-gc) the generation of a page's mark (it changes when the page is written; 0: not marked)
    pub fn gc_code_gen(&self, page: u64) -> u32 {
        self.world
            .code
            .get((page >> 12) as usize)
            .map_or(0, |c| c.load(Ordering::SeqCst))
    }
    /// (engine-gc) the pages holding code that were written since the last call (by this vCPU or told by others)
    pub fn gc_take_written(&mut self) -> Vec<u64> {
        self.drop_written();
        std::mem::take(&mut self.rt.gc_written)
    }
    /// (engine-gc) the mapping epoch for a privilege level (it moves when the mapping may have changed)
    pub fn gc_epoch(&self, cpl: u8) -> u32 {
        self.epoch_of(cpl)
    }
    /// (engine-gc) put a module's bytes where the code host compiles modules from
    pub fn gc_store(&self, wasm: &[u8]) -> (u64, u64) {
        let at = self.world.store_alloc(wasm.len() as u64);
        self.world.space.store_put(at, wasm);
        (at, wasm.len() as u64)
    }
    /// (engine-gc) read guest memory at a linear address as the vCPU sees it now (for decoding), if mapped RAM
    pub fn gc_read(&self, va: u64, out: &mut [u8]) -> bool {
        let st = &self.rt.st;
        let mode = PagingMode::of(st);
        let user = st.cpl() == 3;
        let mut k = 0;
        while k < out.len() {
            let a = va.wrapping_add(k as u64);
            let Ok(l) = paging::walk_peek(&mode, &self.rt.mem, a, Access::Execute, user) else {
                return false;
            };
            let n = (4096 - (a & 0xfff) as usize).min(out.len() - k);
            if self
                .rt
                .mem
                .read(l.page | (a & 0xfff), &mut out[k..k + n])
                .is_err()
            {
                return false;
            }
            k += n;
        }
        true
    }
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
            *rt.ctx32(ctx::COLD_SLOT) = 0;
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
        {
            let mut alive = self.world.alive.lock().unwrap();
            if let Some(e) = alive.get_mut(&u.hash) {
                e.0 -= 1;
                if e.0 == 0 {
                    alive.remove(&u.hash);
                }
            }
        }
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
        if !self.foreign.is_empty() {
            for &(addr, len) in &written {
                for page in (addr >> 12)..=((addr + len.max(1) - 1) >> 12) {
                    self.rt.gc_written.push(page << 12);
                }
            }
        }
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
                self.stats.invalidated += 1;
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
                self.kernel_nonglobal_n += 1;
            }
            unsafe {
                *self.cell(cell) = self.epoch_of(ucpl);
                *self.cell64(cell + 8) = delta;
            }
            self.note_valid(slot, delta, false);
            self.stats.reverified += 1;
            self.verified_again[user as usize] += 1;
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

    /// COUNT (2026-11-23): what this vCPU holds on the VM's heap, in MB by structure (capacities times sizes; a hash
    /// map as its capacity times key, value and a byte).
    fn heap_account(&self) -> String {
        use std::mem::size_of;
        let mb = |b: usize| format!("{:.1}", b as f64 / 1048576.0);
        let map = |cap: usize, kv: usize| cap * (kv + 1);
        let units =
            self.units.capacity() * 8 + self.units.iter().flatten().count() * size_of::<UnitInfo>();
        let mut inner = 0usize;
        for u in self.units.iter().flatten() {
            inner += u.pages.capacity() * size_of::<(u64, u64, u16, u16)>()
                + u.entries.capacity() * 8
                + u.jump_targets.capacity() * 8
                + u.entry_keys.capacity() * size_of::<Key>();
        }
        let interp = self.interp.table.capacity() * size_of::<blocks::Block>()
            + self.interp.ops.capacity() * size_of::<blocks::Op>()
            + self.interp.insns.capacity() * size_of::<Instruction>()
            + self.interp.raw.capacity();
        let tlb: usize = self
            .rt
            .tlb_used
            .iter()
            .chain(self.rt.tlb_used_global.iter())
            .map(|v| v.capacity() * 4)
            .sum();
        let code_pages = map(
            self.rt.code_pages.capacity(),
            8 + size_of::<Vec<(u32, u16, u16)>>(),
        ) + self
            .rt
            .code_pages
            .values()
            .map(|v| v.capacity() * 8)
            .sum::<usize>();
        let built = map(self.built_slots.capacity(), 4 + size_of::<(u32, String)>())
            + self
                .built_slots
                .values()
                .map(|v| v.1.capacity())
                .sum::<usize>();
        format!(
            "HEAP of this processor, MB: units (the list by slot, {} slots of {} bytes) {}, the lists inside the units {}, entry_of {}, by_key {}, heat ({} addresses) {}, known_fn ({}) {}, first stage {}, lists of used table entries {}, code_pages {}, by_pa {}, recent {}, remembered lines {}, counts of builds {}; ",
            self.units.capacity(),
            size_of::<UnitInfo>(),
            mb(units),
            mb(inner),
            mb(map(self.entry_of.capacity(), size_of::<Key>() + 8)),
            mb(map(self.by_key.capacity(), size_of::<Key>() + 4)),
            self.heat.len(),
            mb(map(self.heat.capacity(), size_of::<Key>() + 4)),
            self.known_fn.len(),
            mb(self.known_fn.len() * 24),
            mb(interp),
            mb(tlb),
            mb(code_pages),
            mb(map(self.rt.by_pa.capacity(), 16 + 16)),
            mb(self.recent.capacity() * size_of::<(u64, u8, u32, u32, u64, u32, u64)>()),
            mb(self.warm.table.capacity() * 64),
            mb(built)
        )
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

    /// DIAGNOSTIC: the unit of `slot` is about to run (the writes others told of have been looked at in this turn):
    /// are the bytes of its code in memory the ones it was translated from? If not, a write to its code was not
    /// heard of.
    fn code_audit(&mut self, slot: u32) {
        self.code_audit_counts[0] += 1;
        let (version, want, pages) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.version, u.code_hash, u.pages.clone())
        };
        let now: Vec<Vec<u8>> = pages
            .iter()
            .map(|&(_, pa, first, last)| {
                let mut b = vec![0u8; (last - first) as usize];
                let _ = self.rt.mem.read(pa + first as u64, &mut b);
                b
            })
            .collect();
        if code_hash_of(now.iter().map(|c| c.as_slice())) == want {
            return;
        }
        // (a write told of since this turn looked: the unit goes at the next look; counted apart)
        let pending = self.written.1.load(Ordering::SeqCst) || !self.rt.dirty_units.is_empty();
        self.code_audit_counts[if pending { 1 } else { 2 }] += 1;
        if !pending && self.code_audit_log.len() < 8 {
            let newest = self.world.versions[slot as usize].load(Ordering::SeqCst);
            self.code_audit_log.push(format!(
                "slot {slot} version {version} (newest {newest}), pages {:x?}; rip {:#x}, privilege level {}, turn {}",
                pages.iter().map(|p| (p.1, p.2, p.3)).collect::<Vec<_>>(), self.rt.st.rip, self.rt.st.cpl(), self.stats.turns
            ));
        }
    }

    /// DIAGNOSTIC: user code is about to run. Every remembered translation that is not of a global page should be
    /// what the paging structures say now, or become so within a few interrupts (a change another processor made
    /// reaches this one as an interrupt that has it forget the page). One that stays different was not forgotten
    /// when it had to be.
    fn tlb_audit(&mut self, now: u64) {
        let mode = PagingMode::of(&self.rt.st);
        self.audit_counts[0] += 1;
        for n in 0..2usize {
            let p = self.rt.base.wrapping_add(self.rt.tlb[n] as usize) as *const rt::TlbEntry;
            let mut ks: Vec<u32> = self.rt.tlb_used[n].clone();
            ks.sort_unstable();
            ks.dedup();
            for k in ks {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &*p.add(k as usize) };
                if e.read == rt::NO_PAGE || e._pad & 1 != 0 {
                    continue;
                }
                self.audit_counts[1] += 1;
                if self.entry_differs(&mode, n, e).is_none() {
                    continue;
                }
                self.audit_counts[2] += 1;
                let key = (n as u8, k);
                if !self
                    .audit_open
                    .get(&key)
                    .is_some_and(|o| o.0 == e.read && o.1 == e.delta)
                {
                    self.audit_open.insert(
                        key,
                        (
                            e.read,
                            e.delta,
                            self.interrupts,
                            self.stats.turns,
                            now,
                            false,
                        ),
                    );
                }
            }
        }
    }

    /// DIAGNOSTIC: does the entry (of table `n`) say something else than the paging structures do now? Then: what
    /// the structures say.
    fn entry_differs(&self, mode: &PagingMode, n: usize, e: &rt::TlbEntry) -> Option<String> {
        // (a page's place in the guest's memory, as the entries say it)
        let host0 = self.rt.mem.store_at();
        let now = paging::walk_peek(mode, &self.rt.mem, e.read, Access::Read, n == 1)
            .ok()
            .and_then(|l| {
                self.rt
                    .mem
                    .locate(l.page, 4096)
                    .map(|off| (l.page, host0 + off, l.size, l.writable, l.dirty))
            });
        let same = now.is_some_and(|x| x.1 == e.read.wrapping_add(e.delta));
        // (an entry that lets the page be written: the page is writable and dirty now)
        let wok = e.write == rt::NO_PAGE || now.is_some_and(|x| x.3 && x.4);
        if same && wok {
            return None;
        }
        Some(match now {
            Some(x) => format!(
                "have it at {:#x} (the entry maps {} bytes, writable {}, dirty {})",
                x.0, x.2, x.3, x.4
            ),
            None => "do not map it for this access".to_string(),
        })
    }

    /// DIAGNOSTIC: user code is about to run: the entries found different earlier are looked at again. One that is
    /// gone (or says what the structures say) is counted by how long it lasted; one that has lasted through two
    /// interrupts or 50 ms is reported.
    fn audit_follow(&mut self, now: u64) {
        let mode = PagingMode::of(&self.rt.st);
        // (a page's place in the guest's memory, as the entries say it)
        let host0 = self.rt.mem.store_at();
        let keys: Vec<(u8, u32)> = self.audit_open.keys().copied().collect();
        for key in keys {
            let o = self.audit_open[&key];
            let p = self
                .rt
                .base
                .wrapping_add(self.rt.tlb[key.0 as usize] as usize)
                as *const rt::TlbEntry;
            // SAFETY: the tables are in the linear memory
            let e = unsafe { &*p.add(key.1 as usize) };
            let irq = self.interrupts - o.2;
            let ms = now.wrapping_sub(o.4) / 2_000_000;
            let says = if e.read == o.0 && e.delta == o.1 {
                self.entry_differs(&mode, key.0 as usize, e)
            } else {
                None
            };
            match says {
                None => {
                    self.audit_hist[(irq as usize).min(2)][if ms < 1 {
                        0
                    } else if ms < 10 {
                        1
                    } else if ms < 100 {
                        2
                    } else {
                        3
                    }] += 1;
                    self.audit_open.remove(&key);
                }
                Some(says) => {
                    if !o.5 && (irq >= 2 || ms >= 50) {
                        self.audit_counts[3] += 1;
                        self.audit_open.get_mut(&key).unwrap().5 = true;
                        if self.audit_log.len() < 12 {
                            self.audit_log.push(format!(
                                "table {} page {:#x}: the entry has it at RAM offset {:#x} (lets write: {}, piece of a large page: {}), the paging structures {says}, cr3 {:#x}, rip {:#x}, so for {irq} interrupts, {ms} ms and {} turns",
                                key.0, o.0, o.0.wrapping_add(o.1).wrapping_sub(host0), e.write != rt::NO_PAGE, e._pad >> 1, mode.cr3, self.rt.st.rip, self.stats.turns - o.3
                            ));
                        }
                    }
                }
            }
        }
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
        // (TRIAL S2: a unit that has a translation keeps running it until the new one is installed, which only an
        // installation at once gives: its module is not handed to the compiling thread)
        let was = self.units[slot as usize]
            .as_ref()
            .is_some_and(|u| u.translated);
        // TRIAL form U1: a first translation is asked of the thread that translates; the first stage runs the code
        // until the module is installed
        // (TRIAL form U2: a translation again too; the unit's present translation runs until the new one is installed)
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
            again: false,
        }
    }

    /// TRIAL (`COLD_OUT`): the unit of `slot` has entered its second function `emit::COLD_EVERY` times more (the
    /// blocks the first stage had not run when it was translated). After enough such reports the unit is translated
    /// again: the blocks that have run since (in the first stage, or in the second function, which marks them) go
    /// into the first function.
    fn cold_hit(&mut self, slot: u32, delta: u64, machine: &mut dyn Machine) {
        self.cold_counts[0] += 1;
        if let Some(key) = self.key_at(self.rt.st.rip) {
            self.world.mark_ran(key.pa, 1);
        }
        let Some(u) = self.units.get_mut(slot as usize).and_then(|u| u.as_mut()) else {
            return;
        };
        if !u.translated {
            return;
        }
        u.cold_hits += 1;
        if u.cold_hits < u.cold_need.max(u.wasm / 2048) {
            return;
        }
        // (another vCPU has had it translated again meanwhile: that recipe is taken)
        if u.version != self.world.versions[slot as usize].load(Ordering::SeqCst) {
            u.cold_hits = 0;
            if self.can_take(slot, delta, true) {
                self.translate(slot, machine, None, delta);
                self.cold_counts[2] += 1;
            }
            return;
        }
        if self.inflight.contains(&slot)
            || self
                .pending
                .iter()
                .any(|p| p.units.iter().any(|x| x.0 == slot))
            || !self.world.offthread.load(Ordering::Relaxed)
        {
            return;
        }
        let u = self.units[slot as usize].as_mut().unwrap();
        u.cold_hits = 0;
        u.cold_need = (u.cold_need * 4).min(1 << 20);
        self.cold_counts[1] += 1;
        self.replacing.insert(slot);
        let mut item = self.item(slot, delta);
        item.again = true;
        self.inflight.insert(slot);
        self.stats.offthread[0] += 1;
        self.stats.offthread[1] += 1;
        let cbase = if !DIAG_NO_CBASE
            && self.world.peers.lock().unwrap().len() == 1
            && self.rt.ctx + rt::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let job = Job {
            me: self.me,
            items: vec![item],
            st: self.rt.st.clone(),
            mem: self.rt.mem.clone(),
            cbase,
            tbase: self.host.table_base(),
        };
        self.world.jobs.lock().unwrap().push_back(job);
        self.world.jobs_cv.notify_one();
    }

    /// TRIAL form U1: ask the thread that translates for the unit of `slot`, with the warm units that would be taken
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
            self.stats.followers += 1;
        }
        if self.warm_q.len() > 8192 {
            self.warm_q.drain(..4096);
        }
        for it in &items {
            self.inflight.insert(it.slot);
        }
        self.stats.offthread[0] += 1;
        self.stats.offthread[1] += items.len() as u64;
        let cbase = if !DIAG_NO_CBASE
            && self.world.peers.lock().unwrap().len() == 1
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

    /// TRIAL form U1: take what the thread that translates made for this vCPU: the modules wait for the threads that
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
                // (TRIAL form U2: a unit translated again keeps its present translation until the new one is installed)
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
                self.stats.untranslatable += 1;
                self.stats.offthread[2] += 1;
                if big {
                    self.too_big.insert(slot);
                }
            }
            self.stats.guest_insns += d.guest_insns;
            for (a, b) in self.stats.cat_bytes.iter_mut().zip(d.cat_bytes) {
                *a += b;
            }
            if d.units.is_empty() {
                continue;
            }
            self.stats.modules += 1;
            self.stats.module_bytes += d.len;
            if d.handed {
                self.stats.deferred += 1;
            }
            self.pending.push(PendingModule {
                flag: d.flag,
                at: d.at,
                len: d.len,
                handed: self.stats.interpreted,
                handed_turn: self.stats.turns,
                units: d.units,
            });
            self.stats.longest_queue = self.stats.longest_queue.max(self.pending.len() as u64);
        }
    }

    /// TRIAL S1 (土台: flycast-wasm, ps2web, pico-risc-v, unkernel put several blocks into one module). A module costs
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
                self.stats.followers += 1;
            }
        }
        if self.warm_q.len() > 8192 {
            self.warm_q.drain(..4096);
        }
    }

    /// TRIAL S1: one module of the units' functions; each unit's recipe and its installation.
    /// TRIAL S2 (`defer`): the module is handed to the thread that compiles ahead, if the host has one; the units
    /// are installed when it reports (`install_compiled`), and run by the first stage until then.
    fn finish(&mut self, all: Vec<Prepared>, defer: bool) {
        let (wasm, seconds) = module_of(&all, self.world.space.shared_memory());
        let (at, len) = (self.world.store_alloc(wasm.len() as u64), wasm.len() as u64);
        self.world.space.store_put(at, &wasm);
        let module = Arc::new(Stored {
            world: Arc::downgrade(&self.world),
            at,
            len,
        });
        self.stats.modules += 1;
        self.stats.module_bytes += len;
        let mut made: Vec<(u32, Arc<Recipe>, u64)> = Vec::with_capacity(all.len());
        // (the marks on the pages are held until the units are installed here, or the module is handed over)
        let mut helds = Vec::with_capacity(all.len());
        for (k, p) in all.into_iter().enumerate() {
            let Prepared {
                slot,
                delta,
                orig,
                out,
                entries,
                table,
                lo,
                hi,
                insns,
                pages,
                callees,
                cbase,
                cold: _,
                code,
                _held,
            } = p;
            helds.push(_held);
            self.stats.guest_insns += insns as u64;
            for (a, b) in self.stats.cat_bytes.iter_mut().zip(out.cat_bytes) {
                *a += b;
            }
            let size = out.body.len() as u64;
            if size > 256 << 10 {
                self.stats
                    .big
                    .push((self.stats.entries, orig, (size >> 10) as u32));
            }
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
                    cold: seconds[k],
                    size,
                    lo,
                    hi,
                    code,
                    pages,
                    insns,
                    callees,
                    cbase,
                });
                self.world.count_made(
                    version,
                    recipes.get(&slot).map(|l| l.more.as_slice()),
                    &recipe.more,
                    insns as u64,
                    size,
                );
                self.world.note_entries(
                    slot,
                    self.units[slot as usize].as_ref().unwrap().key.cpl,
                    &recipe.entries,
                    &recipe.pages,
                );
                self.world
                    .count_same(version, &recipe.code, insns as u64, size);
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
                self.stats.deferred += 1;
                self.pending.push(PendingModule {
                    flag,
                    at,
                    len,
                    handed: self.stats.interpreted,
                    handed_turn: self.stats.turns,
                    units: made,
                });
                self.stats.longest_queue = self.stats.longest_queue.max(self.pending.len() as u64);
                return;
            }
        }
        let mut fns = Vec::with_capacity(made.len());
        for (slot, recipe, delta) in &made {
            self.install_books(*slot, recipe, *delta);
            fns.push((*slot, recipe.index));
            fns.extend(recipe.cold);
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
                self.stats.stale += 1;
            }
        }
        drop(helds);
    }

    /// TRIAL S2: install the units of the modules the compiling thread has reported.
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
            self.stats.wait_insns += self.stats.interpreted - p.handed;
            self.stats.wait_turns += self.stats.turns - p.handed_turn;
            let mut fns = Vec::with_capacity(p.units.len());
            let mut installed = Vec::with_capacity(p.units.len());
            for (slot, r, delta) in &p.units {
                // (the unit got a translation another way meanwhile, or a newer recipe)
                let u = self.units[*slot as usize].as_ref().unwrap();
                // (TRIAL form U2: the translation it replaces goes now)
                let replace = self.replacing.remove(slot);
                if (u.translated && !replace)
                    || self.world.versions[*slot as usize].load(Ordering::SeqCst) != r.version
                {
                    self.stats.late += 1;
                    continue;
                }
                if replace {
                    self.kill(*slot);
                    self.stats.offthread[3] += 1;
                }
                self.install_books(*slot, r, *delta);
                // where the code is mapped now: if not where it was translated (another address space is current),
                // the unit is verified when it is next entered
                if !self.verify(*slot, *delta) {
                    let cell = self.units[*slot as usize].as_ref().unwrap().cell;
                    unsafe { *self.cell(cell) = 0 };
                }
                fns.push((*slot, r.index));
                fns.extend(r.cold);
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
                    self.stats.stale += 1;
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
        self.state.store(3, Ordering::Relaxed);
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
        {
            // COUNT: why this vCPU translates the unit itself
            let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
            let (why, note) = match &recipe {
                None => (0, String::new()),
                Some(r) if !(r.cbase == 0 || r.cbase == self.rt.ctx) => (1, String::new()),
                Some(r) if !own.iter().chain(inside.iter()).all(|a| r.more.contains(a)) => (
                    2,
                    format!(
                        "{} learned here, {} in the recipe, inside {:x?}",
                        own.len(),
                        r.more.len(),
                        inside
                    ),
                ),
                Some(r) => {
                    let mut x = (4, String::from("?"));
                    for &(va, pa, first, last) in &r.pages {
                        if self.page_is_at(va, pa, delta) {
                            continue;
                        }
                        match paging::walk(
                            &mode,
                            &self.rt.mem,
                            va.wrapping_add(delta),
                            Access::Read,
                            user,
                        ) {
                            Ok(l) => {
                                x = (
                                    4,
                                    format!(
                                        "page {:#x} of {} (bytes {first}..{last}): recipe {pa:#x}, here {:#x}",
                                        va.wrapping_add(delta),
                                        r.pages.len(),
                                        l.page
                                    ),
                                );
                            }
                            Err(_) => {
                                x = (
                                    3,
                                    format!(
                                        "page {:#x} of {} (bytes {first}..{last}) is not mapped",
                                        va.wrapping_add(delta),
                                        r.pages.len()
                                    ),
                                );
                            }
                        }
                        break;
                    }
                    x
                }
            };
            // (2026-11-23) A recipe that lacks nothing but a page mapped here: the unit is not translated again.
            // The first stage runs the code, which reads the page as the guest does (and so has it mapped); the
            // recipe is taken once the page is there.
            if why == 3 {
                self.why_built[why] += 1;
                return Built::Done(false);
            }
            self.why_built[why] += 1;
            let e = self.built_slots.entry(slot).or_insert((0, String::new()));
            e.0 += 1;
            e.1 = format!(
                "why {why} {note}, version {} of {}",
                self.units[slot as usize].as_ref().unwrap().version,
                self.world.versions[slot as usize].load(Ordering::SeqCst)
            );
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
            self.stats.untranslatable += 1;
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
        // TRIAL form T: for each table of the guest that the function jumps through (`jmp [T + index*8]`), 256 more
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
        let cbase = if !DIAG_NO_CBASE
            && self.world.peers.lock().unwrap().len() == 1
            && self.rt.ctx + rt::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let cover = if COVER {
            self.world.alloc(unit.blocks.len() as u64, 1)
        } else {
            0
        };
        let (out, cold) = emit_split(
            &self.world,
            &mut unit,
            &pages,
            key,
            orig,
            &is_terminal,
            cpl == 3,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            &gotos,
            &mut slot_for,
            &mut op_index,
            cbase,
            cover,
            false,
        );
        if COVER && !out.over {
            self.world.cover.lock().unwrap().push((
                cover,
                cpl == 3,
                unit.blocks.iter().map(|b| b.insns.len() as u16).collect(),
            ));
        }
        // (V8 compiles no function of more than 7,654,321 bytes: such a function stays with the first stage)
        if out.over
            || out.body.len() > 7_000_000
            || cold
                .as_ref()
                .is_some_and(|c| c.1.over || c.1.body.len() > 7_000_000)
        {
            self.stats.untranslatable += 1;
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
            orig,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase,
            cold,
            code,
            _held: held.into_inner(),
        }))
    }

    /// Make the unit of `slot` what `r` built (the module is compiled by the host, here alone).
    fn install(&mut self, slot: u32, r: &Recipe, delta: u64) {
        self.install_books(slot, r, delta);
        let mut fns = vec![(slot, r.index)];
        fns.extend(r.cold);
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
        if let Some((second, _)) = r.cold {
            self.host.reserve_once(second);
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
        let installed_hash;
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (slot, r.version).hash(&mut h);
            let mut handed = self.world.handed.lock().unwrap();
            installed_hash = h.finish();
            self.world
                .alive
                .lock()
                .unwrap()
                .entry(installed_hash)
                .or_insert((0, r.size as u32))
                .0 += 1;
            let new = handed.0.insert(installed_hash);
            handed.1[0] += 1;
            handed.1[1] += r.size;
            handed.1[2] += new as u64;
            handed.1[3] += if new { r.size } else { 0 };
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
        if CODE_AUDIT_EVERY != 0 || CRASH_DUMP {
            u.code_hash = code_hash_of(r.code.iter().map(|c| c.as_slice()));
        }
        u.entry_keys = entry_keys;
        u.insns = r.insns;
        u.hash = installed_hash;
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
        if delta != 0 {
            self.stats.moved[0] += 1;
            self.stats.moved[1] += r.insns as u64;
            self.stats.moved[2] += r.size;
        }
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
        // TRIAL C2: a large unit waits longer before it is translated again: about as many arrivals as make up for
        // translating and compiling its bytes once more (measured: about 0.04 s per MB of wasm on the vCPU's thread;
        // an arrival that leaves the unit for the first stage, about 1.5 microseconds). (The form of unkernel's
        // regions: grown only along an edge taken often, a threshold per KiB of the module.)
        let need = u.retranslate_at.max(u.wasm / 32);
        // TRIAL C3: a unit above this size is closed: it is not translated again for places learned later (the
        // first stage runs from them). (unkernel's regions: one that is full is not grown.)
        const CLOSED_ABOVE: u32 = 256 << 10;
        if u.wasm > CLOSED_ABOVE {
            C3_CLOSED.fetch_add(new as u64, Ordering::Relaxed);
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
                        self.epoch_moved[2] += 1;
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
                        self.epoch_moved[3] += (user || kernel) as u64;
                        self.rt.tlb_flush_page(va)
                    }
                    // (form X: a write of CR3: the translations of global pages stay; so do the kernel's units,
                    // while all of them are on global pages)
                    SysEffect::TlbFlushNonGlobal => {
                        self.epoch_moved[0] += 1;
                        self.move_epoch(false);
                        // (the kernel units on pages that are not global: their verification words are cleared)
                        for slot in std::mem::take(&mut self.kernel_nonglobal) {
                            if let Some(u) = self.units[slot as usize].as_ref() {
                                unsafe { *self.cell(u.cell) = 0 };
                            }
                        }
                        self.rt.tlb_flush_nonglobal();
                        self.stats.flushes += 1;
                    }
                    _ => {
                        self.epoch_moved[1] += 1;
                        self.move_epoch(false);
                        self.move_epoch(true);
                        self.rt.tlb_flush();
                        self.stats.flushes += 1;
                    }
                }
            }
        }
        self.effects = effects;
    }

    /// One instruction by the reference meaning, memory through the table of remembered translations.
    /// DIAGNOSTIC (2026-11-24, for the crash of the guest's node at 4 processors): user code is about to take a
    /// fault that it does not take when all is well (a general-protection fault, or a page fault in the first
    /// 64 KiB): what the objects the registers point at hold is written down: each object, what its first word
    /// (its map, or where V8's GC moved it) points at, and the first words of the 256 KiB chunks they are in (V8's
    /// page flags).
    fn crash_dump_now(&mut self, why: String, rip: u64) {
        if !CRASH_DUMP || self.rt.st.cpl() != 3 || self.crash_dump.len() >= 2 {
            return;
        }
        let g = self.rt.st.gpr;
        let bad = |a: u64| !crate::paging::canonical(a) || a < 0x1_0000;
        let mode = PagingMode::of(&self.rt.st);
        let mem = self.rt.mem.clone();
        let read = |va: u64| {
            paging::walk_peek(&mode, &mem, va, Access::Read, true)
                .ok()
                .and_then(|l| mem.read_u64(l.page | (va & 0xfff)).ok())
        };
        let words = |va: u64, n: u64| -> String {
            let out: Vec<String> = (0..n)
                .map(|k| read(va.wrapping_add(8 * k)).map_or("-".to_string(), |v| format!("{v:x}")))
                .collect();
            let pa = paging::walk_peek(&mode, &mem, va, Access::Read, true)
                .ok()
                .map(|l| l.page | (va & 0xfff));
            format!(
                "at {va:#x} (physical {}): [{}]",
                pa.map_or("none".to_string(), |p| format!("{p:#x}")),
                out.join(" ")
            )
        };
        let names = [
            "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11",
            "r12", "r13", "r14", "r15",
        ];
        let mut objects: Vec<(String, u64)> = (0..16)
            .filter(|k| !matches!(k, 4 | 5 | 13))
            .filter(|&k| g[k] & 3 == 1 && !bad(g[k]))
            .map(|k| (names[k].to_string(), g[k]))
            .collect();
        // (V8's current context, as the isolate has it: rdi or rbx may be the isolate)
        for k in [7usize, 3] {
            if g[k] & 0xfff == 0 && !bad(g[k]) {
                if let Some(c) = read(g[k].wrapping_add(0x158)).filter(|c| c & 3 == 1 && !bad(*c)) {
                    objects.push((format!("[{}+0x158]", names[k]), c));
                }
            }
        }
        let mut text = format!(
            "{why} at {rip:#x}, cr3 {:#x}, turn {}, interrupts {}, registers {:x?}",
            mode.cr3, self.stats.turns, self.interrupts, g
        );
        let mut seen: Vec<u64> = Vec::new();
        for (name, t) in objects {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t);
            let a = t.wrapping_sub(1);
            text += &format!(" || {name} {t:#x}: {}", words(a, 6));
            text += &format!(" | its chunk: {}", words(a & !0x3_ffff, 2));
            if let Some(first) = read(a) {
                let m = first & !1;
                text += &format!(
                    " | its first word {first:#x}{} points {}",
                    if first & 1 == 0 { " (NOT TAGGED)" } else { "" },
                    words(m, 6)
                );
                text += &format!(" | the chunk of that: {}", words(m & !0x3_ffff, 2));
            }
        }
        // The frames (the chain of saved frame pointers): where each returns to, and the two words V8 keeps below the
        // frame pointer (the context or a marker, the function). A word that points at an object whose first word
        // is not tagged (an object V8's GC has moved) is marked MOVED.
        let moved = |v: u64| {
            v & 3 == 1
                && !bad(v)
                && read(v - 1)
                    .is_some_and(|w| w & 1 == 0 && w > 0x1_0000 && crate::paging::canonical(w))
        };
        let show = |v: u64| {
            if moved(v) {
                format!("{v:x} MOVED(to {:x})", read(v - 1).unwrap_or(0))
            } else {
                format!("{v:x}")
            }
        };
        let mut fp = g[5];
        let mut frames = Vec::new();
        let mut rets: Vec<u64> = Vec::new();
        for _ in 0..24 {
            let (Some(next), Some(ret)) = (read(fp), read(fp.wrapping_add(8))) else {
                break;
            };
            rets.push(ret);
            frames.push(format!(
                "fp {fp:x} returns to {ret:x}, [fp-8] {}, [fp-16] {}, [fp-24] {}",
                show(read(fp.wrapping_sub(8)).unwrap_or(0)),
                show(read(fp.wrapping_sub(16)).unwrap_or(0)),
                show(read(fp.wrapping_sub(24)).unwrap_or(0))
            ));
            if next <= fp || next - fp > 0x10_0000 {
                break;
            }
            fp = next;
        }
        text += &format!(" || FRAMES: {}", frames.join(" / "));
        // The code that made the last calls (before the return addresses of the two innermost frames): its bytes in
        // memory now, and every translated unit of this vCPU that has code there: is what it was translated from
        // what memory holds now?
        for &ret in rets.iter().take(2) {
            let at = ret.wrapping_sub(1);
            let Some(l) = paging::walk_peek(&mode, &mem, at, Access::Read, true).ok() else {
                continue;
            };
            let pa = l.page | (at & 0xfff);
            let mut bytes = Vec::new();
            for k in 0..64u64 {
                let a = ret.wrapping_sub(56).wrapping_add(k);
                let b = paging::walk_peek(&mode, &mem, a, Access::Read, true)
                    .ok()
                    .and_then(|l| {
                        let mut x = [0u8; 1];
                        mem.read(l.page | (a & 0xfff), &mut x).ok().map(|_| x[0])
                    });
                bytes.push(b.map_or("--".to_string(), |b| format!("{b:02x}")));
            }
            text += &format!(
                " || CALLER before {ret:x} (physical {pa:#x}, page marked as code: {}), bytes from {:x}: {}",
                self.world.is_code(pa & !0xfff),
                ret.wrapping_sub(56),
                bytes.join(" ")
            );
            let covering: Vec<(u32, u16, u16)> = self
                .rt
                .code_pages
                .get(&(pa & !0xfff))
                .map(|v| {
                    v.iter()
                        .filter(|u| (u.1 as u64) <= pa & 0xfff && pa & 0xfff < u.2 as u64)
                        .copied()
                        .collect()
                })
                .unwrap_or_default();
            text += &format!(" | units of this vCPU with code there: {}", covering.len());
            for (slot, first, end) in covering.into_iter().take(6) {
                let Some(u) = self.units[slot as usize].as_ref() else {
                    continue;
                };
                let now: Vec<Vec<u8>> = u
                    .pages
                    .iter()
                    .map(|&(_, pa, first, last)| {
                        let mut b = vec![0u8; (last - first) as usize];
                        let _ = mem.read(pa + first as u64, &mut b);
                        b
                    })
                    .collect();
                let same = code_hash_of(now.iter().map(|c| c.as_slice())) == u.code_hash;
                let newest = self.world.versions[slot as usize].load(Ordering::SeqCst);
                let mut diff = String::new();
                if let Some(r) = self.world.recipes.lock().unwrap().get(&slot).cloned() {
                    diff = format!("the world's recipe is version {}", r.version);
                    for (k, (was, is)) in r.code.iter().zip(&now).enumerate() {
                        if let Some(d) = was.iter().zip(is.iter()).position(|(a, b)| a != b) {
                            let (lo, hi) = (d.saturating_sub(4), (d + 12).min(was.len()));
                            diff += &format!(
                                ", page {k} differs from byte {} of its code: recipe {:02x?}, memory {:02x?}",
                                d,
                                &was[lo..hi],
                                &is[lo..hi.min(is.len())]
                            );
                            break;
                        }
                    }
                }
                text += &format!(
                    " | slot {slot} (bytes {first}..{end} of the page): translated {}, version {} (newest {newest}), entries {}, its code is what memory holds now: {same}; {diff}",
                    u.translated,
                    u.version,
                    u.entries.len()
                );
            }
        }
        // every word of the stack (16 KiB up from the stack pointer) that points at a moved object
        let mut found = Vec::new();
        let mut n_moved = 0;
        for k in 0..2048u64 {
            let a = g[4].wrapping_add(8 * k);
            let Some(v) = read(a) else { break };
            if moved(v) {
                n_moved += 1;
                if found.len() < 40 {
                    found.push(format!("[{a:x}] = {}", show(v)));
                }
            }
        }
        text += &format!(
            " || STACK (rsp {:x}, rbp {:x}): {n_moved} words point at moved objects: {}",
            g[4],
            g[5],
            found.join(", ")
        );
        self.crash_dump.push(text);
    }

    /// DIAGNOSTIC (`COVER`): of the translations made (every recipe of every unit, by all processors): how many
    /// blocks and guest instructions, and how many of them in blocks that ran; the same by the size of the
    /// translation (guest instructions: up to 50, 200, 1000, more) and for user and kernel code; translations of
    /// which no block ran.
    fn cover_report(&self) -> String {
        if !COVER {
            return String::new();
        }
        let list = self.world.cover.lock().unwrap();
        // [translations, blocks, blocks that ran, instructions, instructions in blocks that ran, translations of which nothing ran, their instructions]
        let mut all = [0u64; 7];
        let mut by_size = [[0u64; 7]; 4];
        let mut by_cpl = [[0u64; 7]; 2];
        // translations by the share of their instructions that ran (tenths)
        let mut hist = [[0u64; 2]; 11];
        for (at, user, blocks) in list.iter() {
            let mut one = [1u64, 0, 0, 0, 0, 0, 0];
            for (k, n) in blocks.iter().enumerate() {
                // SAFETY: a byte of the arena, in the linear memory
                let ran =
                    unsafe { *(self.rt.base.wrapping_add((*at + k as u64) as usize) as *const u8) }
                        != 0;
                one[1] += 1;
                one[3] += *n as u64;
                if ran {
                    one[2] += 1;
                    one[4] += *n as u64;
                }
            }
            if one[2] == 0 {
                one[5] = 1;
                one[6] = one[3];
            }
            let class = match one[3] {
                0..=50 => 0,
                51..=200 => 1,
                201..=1000 => 2,
                _ => 3,
            };
            let tenth = (10 * one[4] / one[3].max(1)) as usize;
            hist[tenth][0] += 1;
            hist[tenth][1] += one[3];
            for k in 0..7 {
                all[k] += one[k];
                by_size[class][k] += one[k];
                by_cpl[*user as usize][k] += one[k];
            }
        }
        format!(
            "COVER [translations, blocks, blocks that ran, guest instructions, instructions in blocks that ran, translations of which nothing ran, their instructions]: all {:?}; by size (up to 50, 200, 1000 instructions, more) {:?}; kernel and user {:?}; translations and their instructions by the tenth of their instructions that ran (0-9%, .., 100%) {:?}; ",
            all, by_size, by_cpl, hist
        )
    }

    /// DIAGNOSTIC: the dispatcher is about to deliver exception `e` raised in translated user code.
    fn crash_fault(&mut self, rip: u64, e: &crate::effect::Exception) {
        if CRASH_DUMP
            && self.rt.st.cpl() == 3
            && (e.vector == 13 || (e.vector == 14 && e.cr2.is_some_and(|a| a < 0x1_0000)))
        {
            self.crash_dump_now(
                format!("exception {} (address {:x?})", e.vector, e.cr2),
                rip,
            );
        }
    }

    /// DIAGNOSTIC: the reference is about to run user instruction `i`: does it use memory at what is not an address?
    fn crash_before(&mut self, i: &Instruction) {
        if !CRASH_DUMP || self.rt.st.cpl() != 3 || self.crash_dump.len() >= 3 {
            return;
        }
        use iced_x86::{OpKind, Register};
        if i.segment_prefix() != Register::None
            || !(0..i.op_count()).any(|k| i.op_kind(k) == OpKind::Memory)
            || i.mnemonic() == iced_x86::Mnemonic::Lea
            || i.mnemonic() == iced_x86::Mnemonic::Nop
        {
            return;
        }
        let g = self.rt.st.gpr;
        let next = i.next_ip();
        let ea = (0..i.op_count())
            .find(|&k| i.op_kind(k) == OpKind::Memory)
            .and_then(|k| {
                i.virtual_address(k, 0, |r, _, _| match r {
                    Register::RIP => Some(next),
                    r if r.is_gpr64() => Some(g[r.number()]),
                    r if r.is_gpr32() => Some(g[r.number()] & 0xffff_ffff),
                    Register::None => Some(0),
                    _ => None,
                })
            });
        if let Some(a) = ea {
            if !crate::paging::canonical(a) || a < 0x1_0000 {
                self.crash_dump_now(
                    format!("the reference runs {i} with memory at {a:#x}"),
                    i.ip(),
                );
            }
        }
    }

    fn ref_step(&mut self, machine: &mut dyn Machine, i: &Instruction) -> Step {
        self.crash_before(i);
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

    /// The first stage (TRIAL C1, see `interp.rs`): run code that is not translated from RIP on, block by block.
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
                self.at.store(4 << 56, Ordering::Relaxed);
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
                self.at.store(0, Ordering::Relaxed);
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
            self.at
                .store(3 << 56 | (rip & 0xff_ffff_ffff), Ordering::Relaxed);
            if !valid {
                if !self
                    .interp
                    .build(slot, pa, rip, cpl, &self.rt.mem, at, is_sys_cached)
                {
                    return (n, call, n > 0 && !arrived, None);
                }
                if COLD_OUT() {
                    self.world
                        .mark_ran(pa, self.interp.table[slot].bytes as u64);
                }
            }
            let b = &mut self.interp.table[slot];
            if arrived {
                // An arrival from inside the stage goes on without the dispatcher only at an address that is not
                // an entry of a translated unit (looked up once per change of the entries); the first and every
                // sixteenth are reported, so that the dispatcher's count of arrivals goes on.
                if b.checked != self.xl_count {
                    if self.entry_of.contains_key(&Key { pa, cpl })
                        || (!self.foreign.is_empty() && self.foreign.contains(&(pa, cpl)))
                    {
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
                let limit = if blocks::CHECK { 1 } else { usize::MAX };
                let before = if blocks::CHECK {
                    self.check_before(machine, first + k, rip0)
                } else {
                    None
                };
                self.at
                    .store(2 << 56 | (rip0 & 0xff_ffff_ffff), Ordering::Relaxed);
                let out = blocks::run_ops(
                    &mut self.rt.st,
                    &mut self.interp.lazy,
                    &self.interp.ops[first..first + nops],
                    k,
                    limit,
                    rip0,
                    &env,
                );
                self.at.store(0, Ordering::Relaxed);
                if let Some(c) = before {
                    if !matches!(out, Out::Ref(_) | Out::Slow(_)) {
                        self.check_after(c, first + k, machine);
                    }
                }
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
                        self.at.store(
                            1 << 56 | (i.mnemonic() as u64) << 40 | (i.ip() & 0xff_ffff_ffff),
                            Ordering::Relaxed,
                        );
                        let r = self.ref_step(machine, &i);
                        self.at.store(0, Ordering::Relaxed);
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

    /// TRIAL (the comparing build): the reference meaning of the record at `at`, on a copy of the state.
    fn check_before(
        &mut self,
        machine: &mut dyn Machine,
        at: usize,
        rip0: u64,
    ) -> Option<(ArchState, Vec<(u64, Vec<u8>)>, bool)> {
        let op = self.interp.ops[at];
        if matches!(op.kind, blocks::K::Ref | blocks::K::Slow) {
            return None;
        }
        let i = self.interp.insns[at];
        let mut c = self.rt.st.clone();
        c.rflags = (c.rflags & !rflags::ARITH) | self.interp.lazy.arith(&self.rt.st);
        c.rip = rip0.wrapping_add(op.off as u64);
        let mut fills = Vec::new();
        let mut fx = Vec::new();
        let (r, writes) = {
            let mut tm = first::TableMem {
                base: self.rt.base,
                tlb: self.rt.tlb,
                walk: WalkMem {
                    mem: self.mem(),
                    platform: machine,
                },
                fills: &mut fills,
            };
            let mut cap = blocks::Capture {
                inner: &mut tm,
                writes: Vec::new(),
            };
            let r = crate::step::step_known(&mut c, &mut cap, &i, false, &mut fx);
            (r, cap.writes)
        };
        Some((c, writes, matches!(r, Step::Done) && fx.is_empty()))
    }

    fn check_after(
        &mut self,
        (c, writes, ok): (ArchState, Vec<(u64, Vec<u8>)>, bool),
        at: usize,
        machine: &mut dyn Machine,
    ) {
        self.interp.checked_ops += 1;
        let i = self.interp.insns[at];
        let flags = (self.rt.st.rflags & !rflags::ARITH) | self.interp.lazy.arith(&self.rt.st);
        let mut what = Vec::new();
        if !ok {
            what.push("the reference did not simply complete".to_string());
        }
        for r in 0..16 {
            if c.gpr[r] != self.rt.st.gpr[r] {
                what.push(format!(
                    "r{r} {:#x}, the reference {:#x}",
                    self.rt.st.gpr[r], c.gpr[r]
                ));
            }
        }
        if c.rip != self.rt.st.rip {
            what.push(format!(
                "rip {:#x}, the reference {:#x}",
                self.rt.st.rip, c.rip
            ));
        }
        if c.rflags != flags {
            what.push(format!(
                "rflags {:#x}, the reference {:#x}",
                flags, c.rflags
            ));
        }
        let mut fills = Vec::new();
        for (va, bytes) in &writes {
            let mut got = vec![0u8; bytes.len()];
            let mut tm = first::TableMem {
                base: self.rt.base,
                tlb: self.rt.tlb,
                walk: WalkMem {
                    mem: self.mem(),
                    platform: machine,
                },
                fills: &mut fills,
            };
            if tm.read(&self.rt.st, *va, &mut got, false).is_err() || &got != bytes {
                what.push(format!("at {va:#x} {got:x?}, the reference {bytes:x?}"));
            }
        }
        if !what.is_empty() {
            self.interp.mismatch_count += 1;
            if self.interp.mismatches.len() < 24 {
                self.interp
                    .mismatches
                    .push(format!("{:#x} {}: {}", i.ip(), i, what.join("; ")));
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
            if std::mem::take(&mut self.gc_poll) {
                self.foreign_hit = true;
                return Exit::Stopped;
            }
            if AUDIT_EVERY != 0
                && self.rt.st.cpl() == 3
                && (!self.audit_open.is_empty() || self.stats.turns % AUDIT_EVERY == 0)
            {
                let now = machine.tsc();
                if !self.audit_open.is_empty() {
                    self.audit_follow(now);
                }
                if self.stats.turns % AUDIT_EVERY == 0 {
                    self.tlb_audit(now);
                }
            }
            self.state.store(0, Ordering::Relaxed);
            self.phase.store(1, Ordering::Relaxed);
            // (an exchange is a locked instruction: mostly there is nothing to take)
            let attn = if self.attention().load(Ordering::SeqCst) != 0 {
                self.attention().swap(0, Ordering::SeqCst)
            } else {
                0
            };
            if attn & ATTN_STOP != 0 {
                self.state.store(5, Ordering::Relaxed);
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
            // TRIAL form U1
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
            // TRIAL S2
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
            self.phase.store(2, Ordering::Relaxed);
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
                self.state.store(5, Ordering::Relaxed);
                return Exit::Halted;
            }

            self.phase.store(8, Ordering::Relaxed);
            // (engine-gc: code the other engine runs)
            let skip = std::mem::replace(&mut self.foreign_skip, u64::MAX);
            if !self.foreign.is_empty()
                && self.rt.st.rip != skip
                && self
                    .foreign_va
                    .contains(&(self.rt.st.rip, self.rt.st.cpl()))
                && self.rt.st.long_mode_code()
                && !self.rt.st.interrupt_shadow
            {
                if let Some(key) = self.key_at(self.rt.st.rip) {
                    if self.foreign.contains(&(key.pa, key.cpl)) {
                        self.foreign_hit = true;
                        return Exit::Stopped;
                    }
                }
            }
            // translated code, if RIP is an entry of a unit that can run now
            let rip = self.rt.st.rip;
            let at_call = std::mem::take(&mut self.at_call);
            let by_jump = std::mem::take(&mut self.by_jump);
            let straight = std::mem::take(&mut self.straight);
            let mut run = None;
            // TRIAL C1: arrivals the first stage did not report are counted with this one; whether RIP was seen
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
                                self.stats.followed += 1;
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
                            // TRIAL (2026-11-26, `TAKE_HEAT`): only from that heat on. In Chromium an installation costs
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
                                        self.taken_early[run.is_some() as usize] += 1;
                                    }
                                }
                            }
                            let h = self.heat.entry(key).or_insert(0);
                            let before = *h;
                            *h += (if at_call { 8 } else { 1 }) * weight;
                            if self.gc_hot != 0
                                && at_call
                                && before < self.gc_hot
                                && *h >= self.gc_hot
                            {
                                self.gc_wants.push((key.pa, key.cpl, rip));
                                self.gc_poll = true;
                            }
                            // TRIAL S1: a function that has become warm may be taken along by a translation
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
                                        // (TRIAL S2: the function's module is being compiled: the address is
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
                if CODE_AUDIT_EVERY != 0 && self.stats.turns % CODE_AUDIT_EVERY == 0 {
                    self.code_audit(slot);
                }
                {
                    let cell = self.units[slot as usize].as_ref().unwrap().cell;
                    let generation = unsafe { *self.cell(cell + 4) };
                    self.recent[(rip >> 1) as usize & (RECENT - 1)] =
                        (rip, self.rt.st.cpl(), slot, idx, cell, generation, delta);
                }
                // Pages that got code since this vCPU last looked: what it remembers of them might let it write
                // them directly. While it is inside translated code, the others can see that it has taken note.
                self.phase.store(3, Ordering::Relaxed);
                self.take_note();
                self.state.store(1, Ordering::Relaxed);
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
                    // TRIAL E2: through the function that catches what the glue throws
                    unsafe { *self.rt.ctx32(ctx::ENTER) = self.rt.tbase + slot };
                    let status = self.host.call(rt::GLUE_BASE as u32);
                    self.stats.entries += 1;
                    let reason = if status == EXITED {
                        unsafe { *self.rt.ctx32(ctx::WHY) }
                    } else {
                        rt::why::RETURNED
                    };
                    self.stats.back[reason as usize] += 1;
                    if COUNT_NO_UNIT && reason == rt::why::NO_UNIT {
                        let target = unsafe { *self.rt.ctx64(ctx::RIP) };
                        *self.no_unit.entry(target).or_insert(0) += 1;
                        let why = self.why_no_unit(target);
                        self.no_unit_why[why] += 1;
                    }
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
                        self.short_end[if !simple { 0 } else { 1 }] += 1;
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
                            self.short_end[if r.0 == 0 {
                                2
                            } else if r.0 != next || r.1 != cpl {
                                3
                            } else {
                                4
                            }] += 1;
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
                        self.short_looked += 1;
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
                            self.short_end[5] += 1;
                            break;
                        }
                        self.verified_short += 1;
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
                self.phase.store(4, Ordering::Relaxed);
                self.state.store(0, Ordering::Relaxed);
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
                    self.crash_fault(self.rt.st.rip, &e);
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
                if COLD_OUT() {
                    let s = unsafe { *self.rt.ctx32(ctx::COLD_SLOT) };
                    if s != 0 {
                        unsafe { *self.rt.ctx32(ctx::COLD_SLOT) = 0 };
                        let d = unsafe { *self.rt.ctx64(ctx::COLD_DELTA) };
                        self.cold_hit(s - 1, d, machine);
                    }
                }
                if unsafe { *self.rt.ctx32(ctx::STEP) } == 0 {
                    continue;
                }
                // the unit stopped in front of an instruction it does not translate: fall through to the reference
            }

            if run.is_none() {
                let why = if COUNT_FIRST {
                    self.why_first(rip, straight)
                } else {
                    0
                };
                // (the first stage writes through the remembered translations, as translated code does)
                self.take_note();
                self.state.store(4, Ordering::Relaxed);
                let (n, call, straight, last) =
                    self.warm_run(machine, not_entry && self.xl_count == xl0);
                if COUNT_FIRST {
                    self.first_why[why][0] += 1;
                    self.first_why[why][1] += n as u64;
                }
                self.seen.store(u64::MAX, Ordering::SeqCst);
                self.phase.store(9, Ordering::Relaxed);
                self.state.store(0, Ordering::Relaxed);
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
            self.phase.store(5, Ordering::Relaxed);
            // (a call makes the next address the entry of a function)
            let decoded = crate::step::decode(&self.rt.st, &mut wm).ok();
            if run.is_some() {
                if let Some(i) = &decoded {
                    *self.stats.stepped.entry(i.mnemonic()).or_insert(0) += 1;
                    let e = self
                        .stats
                        .stepped_forms
                        .entry((i.code(), self.rt.st.cpl()))
                        .or_insert((0, String::new()));
                    e.0 += 1;
                    if e.1.is_empty() {
                        e.1 = format!("{i}");
                    }
                }
            }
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
            if let Some(i) = &decoded {
                self.crash_before(i);
            }
            let mem = self.mem();
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            self.phase.store(6, Ordering::Relaxed);
            let r = step(&mut self.rt.st, &mut wm, &mut self.effects);
            self.stats.interpreted += 1;
            self.phase.store(7, Ordering::Relaxed);
            self.apply_effects();
            self.phase.store(0, Ordering::Relaxed);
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
        let mut stepped: Vec<_> = self.stats.stepped.iter().collect();
        stepped.sort_by_key(|e| std::cmp::Reverse(*e.1));
        let top: Vec<String> = stepped.iter().take(12).map(|(m, n)| format!("TRIAL big units: {}; ", emit::PLAN_BIG.lock().unwrap().join(" || ")) + &format!("TRIAL plan why {:?}; ", emit::PLAN_WHY.iter().map(|a| a.load(std::sync::atomic::Ordering::Relaxed)).collect::<Vec<_>>()) + &format!("TRIAL base: direct {} validations {}; ", unsafe { *self.rt.ctx64(704) }, unsafe { *self.rt.ctx64(712) }) + &format!("TRIAL stack: direct {} planned-but-not-ok {} | activations ok {} not-ok {} unplanned-user {} | table checks emitted-path {} | the unchecked mode ended: on an edge off the plan {} after a call {} at an indirect jump inside the unit {}; ", unsafe { *self.rt.ctx64(656) }, unsafe { *self.rt.ctx64(664) }, unsafe { *self.rt.ctx64(672) }, unsafe { *self.rt.ctx64(680) }, unsafe { *self.rt.ctx64(688) }, unsafe { *self.rt.ctx64(696) }, unsafe { *self.rt.ctx64(720) }, unsafe { *self.rt.ctx64(728) }, unsafe { *self.rt.ctx64(736) }) + &format!("{m:?} {n}")).collect();
        let mut s = self.stats.clone();
        s.stepped.clear();
        let forms = {
            let mut v: Vec<_> = s.stepped_forms.drain().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1.0));
            v.iter()
                .take(24)
                .map(|((_, cpl), (n, text))| format!("{text} (privilege level {cpl}) {n}"))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let big = std::mem::take(&mut s.big);
        let total: u64 = s.cat_bytes.iter().sum();
        let cats: Vec<String> = emit::CATS
            .iter()
            .zip(s.cat_bytes)
            .map(|(n, b)| format!("{n} {:.1}%", 100.0 * b as f64 / total.max(1) as f64))
            .collect();
        let big: Vec<String> = big
            .iter()
            .map(|(at, f, kb)| format!("{f:#x} {kb} KB at entry {at}"))
            .collect();
        let back: Vec<String> = rt::why::NAMES
            .iter()
            .zip(s.back)
            .map(|(n, k)| format!("{n} {k}"))
            .collect();
        let handed = self.world.handed.lock().unwrap().1;
        let alive = self
            .world
            .alive
            .lock()
            .unwrap()
            .values()
            .fold((0u64, 0u64, 0u64), |a, e| {
                (a.0 + 1, a.1 + e.1 as u64, a.2 + e.0 as u64 * e.1 as u64)
            });
        let mut live: Vec<&UnitInfo> = self
            .units
            .iter()
            .flatten()
            .map(|u| &**u)
            .filter(|u| u.translated)
            .collect();
        live.sort_by_key(|u| std::cmp::Reverse(u.wasm));
        let largest: Vec<String> = live
            .iter()
            .take(10)
            .map(|u| {
                format!(
                    "entry {:#x} cpl {} code {:#x}..{:#x} {} insns {} entries {} KB of wasm",
                    u.orig,
                    u.key.cpl,
                    u.lo,
                    u.hi,
                    u.insns,
                    u.entries.len(),
                    u.wasm / 1024
                )
            })
            .collect();
        let (n, insns, wasm) = live.iter().fold((0u64, 0u64, 0u64), |a, u| {
            (a.0 + 1, a.1 + u.insns as u64, a.2 + u.wasm as u64)
        });
        // TRIAL form A1: where the block is (written into the code as a constant when below 2 GiB)
        format!(
            "FORM U1/U2: jobs {}, units asked {}, not translated {}, units translated again there {}; ",
            self.stats.offthread[0],
            self.stats.offthread[1],
            self.stats.offthread[2],
            self.stats.offthread[3]
        ) + &self.heap_account()
            + &format!(
                "CRASH SITES {}: {}; ",
                self.crash_dump.len(),
                self.crash_dump.join(" ### ")
            )
            + &{
                // the most frequent targets without a unit: how often, and what this vCPU knows of the place now
                let mut v: Vec<(u64, u64)> = self.no_unit.iter().map(|(a, n)| (*a, *n)).collect();
                v.sort_by_key(|x| std::cmp::Reverse(x.1));
                let total: u64 = v.iter().map(|x| x.1).sum();
                let top: Vec<String> = v
                    .iter()
                    .take(16)
                    .map(|&(a, n)| {
                        let what = match self.by_va_now(a) {
                            None => "its page is not mapped for the processor's present mode".to_string(),
                            Some((key, slot)) => match slot {
                                None => format!("no slot (heat {})", self.heat.get(&key).copied().unwrap_or(0)),
                                Some(slot) => {
                                    let u = self.units[slot as usize].as_ref().unwrap();
                                    format!("slot {slot}: translated {}, {} instructions, too big {}, an entry now {}, heat {}", u.translated, u.insns, self.too_big.contains(&slot), self.entry_of.contains_key(&key), self.heat.get(&key).copied().unwrap_or(0))
                                }
                            },
                        };
                        format!("{a:#x} {n} times ({what})")
                    })
                    .collect();
                format!(
                    "COUNT calls whose target had no unit: {total} to {} places; the most frequent: {}; COUNT the same by what stood in the way [page not mapped for execution, nobody has a unit that begins there, too large, under way, no recipe yet, recipe for one block, recipe lacks an entry, a page of the recipe is not mapped here, a page is mapped to something else, nothing] {:?}, and for the recipes that lacked a mapped page [arrivals, pages of the recipes, of those not mapped, arrivals at which the target's own page was among them] {:?}; ",
                    v.len(),
                    top.join(" | "),
                    self.no_unit_why,
                    self.no_unit_pages
                )
            }
            + &format!(
                "COUNT the short path ended because [the reason is not one it takes, attention or exception or step, no recent entry at the place, another address at the place, the unit was translated again, not verified here] {:?}, verified again in the short path {}, entries the short path looked up itself {}; COUNT accesses to devices from translated code and the first stage {}, of those that left an interrupt pending for this processor {}; ",
                self.short_end,
                self.verified_short,
                self.short_looked,
                self.rt.device_accesses[0],
                self.rt.device_accesses[1]
            )
            + &self.cover_report()
            + &format!(
                "AUDIT of code about to run [units looked at, bytes differ and a write is waiting to be looked at, bytes differ and none is] {:?}: {}; ",
                self.code_audit_counts,
                self.code_audit_log.join(" || ")
            )
            + &format!(
                "AUDIT of the remembered translations [audits, entries looked at, different from the paging structures, of those still so after 2 interrupts or 50 ms] {:?}, ended by interrupts meanwhile (0, 1, 2 or more) and time (under 1 ms, 10 ms, 100 ms, longer) {:?}, still open {}: {}; ",
                self.audit_counts,
                self.audit_hist,
                self.audit_open.len(),
                self.audit_log.join(" || ")
            )
            + &format!(
                "COUNT [writes of CR3, flushes of everything, flushes of one page, of those that moved an epoch] {:?}, kernel units found on pages that are not global: {}; entries replaced because the page was at another place than they said: {}; entries ended by INVLPG beyond the one page [pieces of 2 MiB mappings, of 1 GiB mappings] {:?}; units verified again [kernel, user] {:?}, of those in the short path {}; recipes taken at the first arrival [not run at once, run at once] {:?}; ",
                self.epoch_moved,
                self.kernel_nonglobal_n,
                self.rt.fill_moved,
                self.rt.ended_large,
                self.verified_again,
                self.verified_short,
                self.taken_early
            )
            + &format!(
                "COUNT the instructions the reference ran for translated code, by form: {forms}; "
            )
            + &format!(
                "COUNT M1 memory accesses of translated code {:?}: {:?}; ",
                emit::M1_NAMES,
                (0..8)
                    .map(|k| unsafe { *self.rt.ctx64(emit::M1_OFF + 8 * k) })
                    .collect::<Vec<_>>()
            )
            + &self.region_report()
            + &format!(
                "COUNT emitter [656 direct stack, 664 direct fallback, 696 table checks, 704 direct base, 712 base validations]: {:?}; ",
                [656u64, 664, 696, 704, 712]
                    .iter()
                    .map(|&o| unsafe { *self.rt.ctx64(o) })
                    .collect::<Vec<_>>()
            )
            + &format!(
                "COUNT the runtime computed the flags for translated code, by kind of record [explicit, add, adc, sub, sbb, logic, inc, dec, shl, shr, sar, mul]: {:?}; COUNT translations remembered after a slow access with the walk of that access: {}; COUNT (all) merge blocks emitted with the kind of the flags record known: {}; ",
                self.rt.flag_calls,
                self.rt.fill_reused,
                emit::MERGE_KNOWN.load(Ordering::Relaxed)
            )
            + &format!(
                "COUNT the first stage by why the code had no translation to run {:?}, [visits, instructions] each: {:?}; ",
                FIRST_WHY, self.first_why
            )
            + &format!(
                "SAMPLES in the dispatcher by its part {:?}: {:?}; ",
                PHASES,
                self.world
                    .phases
                    .lock()
                    .unwrap()
                    .get(self.me)
                    .copied()
                    .unwrap_or_default()
            )
            + &format!(
                "SAMPLES of what this processor's thread was doing, about one a millisecond [dispatcher, translated code, -, translating, first stage, halted or stopped]: {:?}; ",
                self.world
                    .samples
                    .lock()
                    .unwrap()
                    .get(self.me)
                    .copied()
                    .unwrap_or_default()
            )
            + &{
                let mut top: Vec<(&u32, &(u32, String))> = self.built_slots.iter().collect();
                top.sort_by_key(|x| std::cmp::Reverse(x.1.0));
                format!(
                    "COUNT built here because [no recipe, other block, entries missing, page not mapped, page elsewhere] {:?}; most often: {}; ",
                    self.why_built,
                    top.iter()
                        .take(4)
                        .map(|(s, (n, why))| format!(
                            "{:#x} ({} insns) {n} times, last: {why}",
                            self.units[**s as usize].as_ref().map_or(0, |u| u.orig),
                            self.units[**s as usize].as_ref().map_or(0, |u| u.insns)
                        ))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            }
            + &format!(
                "TRIAL form A1: the vCPU's block at {:#x}, {}; ",
                self.rt.ctx,
                if self.rt.ctx + rt::BLOCK_BYTES < 1 << 31 {
                    "a constant in the code"
                } else {
                    "through the local (above 2 GiB)"
                }
            )
            + &format!(
                "the engine holds: {}; ",
                WarmEngine::holdings_of(&self.world)
            )
            + &format!(
                "{:?}; translated code came back because: {}; memory accesses that walked the paging structures: {}; run by the reference for translated code: {}; live units: {n}, {insns} guest instructions, {wasm} bytes of wasm; arena: blocks {} MB, tables of entries {} MB; entries of the live units {}; by guest instructions per unit {}; all vCPUs together handed the host {} modules ({} MB), {} of them different ({} MB); installed now, counting equal bytes once: {} modules, {} MB, and counting them per vCPU: {} MB; largest: {}; bytes of translated code: {}; misses: crossing a page {}, write to a page with code {}, device {}, other {} (of which the entry held another page {}, the page was remembered but not for writing {}); operations done by the runtime: {}; large translations ({}): {}",
                s,
                back.join(", "),
                self.rt.slow_accesses,
                top.join(", "),
                self.world.arena_used[0].load(Ordering::SeqCst) >> 20,
                self.world.arena_used[1].load(Ordering::SeqCst) >> 20,
                live.iter().map(|u| u.entries.len() as u64).sum::<u64>(),
                {
                    let mut out = String::new();
                    let mut below = 0;
                    for limit in [50u32, 200, 1000, 5000, u32::MAX] {
                        let (n, i, w) = live
                            .iter()
                            .filter(|u| u.insns >= below && u.insns < limit)
                            .fold((0u64, 0u64, 0u64), |a, u| {
                                (a.0 + 1, a.1 + u.insns as u64, a.2 + u.wasm as u64)
                            });
                        out += &format!(
                            "[{below}..{}): {n} units {i} insns {} MB; ",
                            if limit == u32::MAX {
                                "".to_string()
                            } else {
                                limit.to_string()
                            },
                            w >> 20
                        );
                        below = limit;
                    }
                    out
                },
                handed[0],
                handed[1] >> 20,
                handed[2],
                handed[3] >> 20,
                alive.0,
                alive.1 >> 20,
                alive.2 >> 20,
                largest.join(" | "),
                cats.join(", "),
                self.rt.miss_cross,
                self.rt.miss_code,
                self.rt.miss_device,
                self.rt.miss_fill,
                self.rt.miss_conflict,
                self.rt.miss_upgrade,
                {
                    let ops = self.world.ops.read().unwrap();
                    let mut v: Vec<(u64, &rt::Op)> =
                        self.rt.op_counts.iter().copied().zip(ops.iter()).collect();
                    v.sort_by_key(|e| std::cmp::Reverse(e.0));
                    v.iter()
                        .take(14)
                        .map(|(n, op)| format!("{op:?} {n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                big.len(),
                big.join(" | ")
            )
            + &{
                // TRIAL C1
                let it = &self.interp;
                let mut h: Vec<_> = it.ref_hist.iter().collect();
                h.sort_by_key(|e| std::cmp::Reverse(*e.1));
                format!(
                    "; S2: modules handed to the compiling thread {}, units translated another way meanwhile {}, units whose code had changed {}, first-stage instructions while a module was pending {}, dispatcher turns {}, most modules pending at once {}; S1: modules built {} ({} bytes), units taken along {}; C3: places learned inside closed units {}; L1: locals declared {} over {} translations (94 each before); E2: misses emitted through the glue {}, with their own check {}, exceptions thrown {}; C1 first stage: {} instructions by the handlers, {} by the reference because the form has no handler, {} by the reference because the table did not cover the access; blocks decoded {} (of which {} over another block, {} because the bytes had changed), cache emptied {}; arrivals inside the stage: {} went on, {} reported to the dispatcher, {} left because the address is an entry of a translated unit; no handler, most frequent: {}; compared with the reference {}, differed {}: {}",
                    self.stats.deferred,
                    self.stats.late,
                    self.stats.stale,
                    self.stats.wait_insns,
                    self.stats.wait_turns,
                    self.stats.longest_queue,
                    self.stats.modules,
                    self.stats.module_bytes,
                    self.stats.followers,
                    C3_CLOSED.load(Ordering::Relaxed),
                    emit::L1_LOCALS[0].load(Ordering::Relaxed),
                    emit::L1_LOCALS[1].load(Ordering::Relaxed),
                    emit::E2_SITES[0].load(Ordering::Relaxed),
                    emit::E2_SITES[1].load(Ordering::Relaxed),
                    unsafe { *self.rt.ctx64(ctx::THROWN) },
                    it.by_handler,
                    it.by_reference,
                    it.missed,
                    it.built,
                    it.built_over,
                    it.built_changed,
                    it.resets,
                    it.chained,
                    it.reported,
                    it.left_unchecked,
                    h.iter()
                        .take(28)
                        .map(|(m, n)| format!("{m:?} {n}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    it.checked_ops,
                    it.mismatch_count,
                    it.mismatches.join(" || ")
                )
            }
    }
}

/// TRIAL form U1: read `out.len()` bytes at offset `off` of the physical page `pa` as first read in this translation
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

/// TRIAL (`COLD_OUT`): the module of some units: the first function of each, in order (function `k` is unit `k`'s),
/// then the second functions of those that have one. Returns, per unit, the table slot and the function index of
/// its second function.
fn module_of(all: &[Prepared], shared_memory: bool) -> (Vec<u8>, Vec<Option<(u32, u32)>>) {
    let mut bodies: Vec<&emit::Emitted> = all.iter().map(|p| &p.out).collect();
    let mut seconds = Vec::with_capacity(all.len());
    for p in all {
        seconds.push(p.cold.as_ref().map(|(slot, e)| {
            bodies.push(e);
            (*slot, bodies.len() as u32 - 1)
        }));
    }
    (emit::module(&bodies, shared_memory), seconds)
}

/// Translate `unit` into one function. (The PoC's form that put the blocks the first stage had not run into a second
/// function was off in the engine that was measured; what is left of it goes with step 2 of design/engine-warm-ja.md.)
#[allow(clippy::too_many_arguments)]
fn emit_split(
    _world: &World,
    unit: &mut unit::Unit,
    _pages: &[(u64, u64, u16, u16)],
    _key: Key,
    _orig: u64,
    is_terminal: &dyn Fn(&Instruction) -> bool,
    user: bool,
    slot: u32,
    tbase: u32,
    table: Option<emit::EntryTable>,
    gotos: &[u64],
    slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
    op_index: &mut dyn FnMut(rt::Op) -> u32,
    cbase: u64,
    cover: u64,
    _whole: bool,
) -> (emit::Emitted, Option<(u32, emit::Emitted)>) {
    (
        emit::emit(
            unit,
            is_terminal,
            user,
            slot,
            tbase,
            table,
            gotos,
            slot_for,
            op_index,
            cbase,
            cover,
        ),
        None,
    )
}

/// DIAGNOSTIC: a hash of the code bytes of a unit, page by page.
fn code_hash_of<'a>(parts: impl Iterator<Item = &'a [u8]>) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        h = (h ^ part.len() as u64).wrapping_mul(0x0000_0100_0000_01b3);
        for b in part {
            h = (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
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

/// TRIAL form U1: one module of the job's units, made on the thread that translates.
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
        if !it.again
            && world
                .recipes
                .lock()
                .unwrap()
                .get(&it.slot)
                .is_some_and(|r| {
                    (r.cbase == 0 || r.cbase == job.cbase)
                        && it.more.iter().all(|a| r.more.contains(a))
                })
        {
            world.jobs_skipped.fetch_add(1, Ordering::Relaxed);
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
        cat_bytes: [0; emit::CATS.len()],
        slots,
    };
    if all.is_empty() {
        d.more = more;
        return d;
    }
    let (wasm, seconds) = module_of(&all, world.space.shared_memory());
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
            orig: _,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase,
            cold: _,
            code: _,
            _held,
        } = p;
        d.guest_insns += insns as u64;
        for (a, b) in d.cat_bytes.iter_mut().zip(out.cat_bytes) {
            *a += b;
        }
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
                cold: seconds[k],
                size,
                lo,
                hi,
                code,
                pages,
                insns,
                callees,
                cbase,
            });
            world.count_made(
                version,
                recipes.get(&slot).map(|l| l.more.as_slice()),
                &r.more,
                insns as u64,
                size,
            );
            if let Some(it) = job.items.iter().find(|i| i.slot == slot) {
                world.note_entries(slot, it.key.cpl, &r.entries, &r.pages);
            }
            world.count_same(version, &r.code, insns as u64, size);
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

/// TRIAL form U1: `WarmVcpu::build` for the thread that translates: the same unit, from copies of the pages taken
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
    let cover = if COVER {
        world.alloc(unit.blocks.len() as u64, 1)
    } else {
        0
    };
    // (a translation asked for because the unit kept entering its second function is one function: the unit has
    // shown that what was cold when it was first translated is not; splitting it again would ask for more of these)
    let (out, cold) = emit_split(
        world,
        &mut unit,
        &pages,
        key,
        orig,
        &is_terminal,
        cpl == 3,
        slot,
        job.tbase,
        table.as_ref().map(|t| t.0),
        &gotos,
        &mut slot_for,
        &mut op_index,
        job.cbase,
        cover,
        it.again,
    );
    if COVER && !out.over {
        world.cover.lock().unwrap().push((
            cover,
            cpl == 3,
            unit.blocks.iter().map(|b| b.insns.len() as u16).collect(),
        ));
    }
    if out.over
        || out.body.len() > 7_000_000
        || cold
            .as_ref()
            .is_some_and(|c| c.1.over || c.1.body.len() > 7_000_000)
    {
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
            orig,
            out,
            entries,
            table,
            lo,
            hi,
            insns,
            pages,
            callees,
            cbase: job.cbase,
            cold,
            code: Vec::new(),
            _held: Held(world.clone(), Vec::new(), job.me),
        },
        code,
        more,
    ))
}
