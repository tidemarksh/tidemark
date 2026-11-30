//! The translating engine's dispatcher, for every instruction set. Code that has not run
//! often enough is run by the instruction set's block interpreter; a function whose entry is reached often enough is
//! translated into wasm, as a unit (one function of the guest, with what was learned of it), on a thread of its own
//! that translates for every vCPU; several units go into one module, which threads of the host compile ahead; a
//! vCPU takes the translation another vCPU made of the same code. What depends on the instruction set is behind
//! [`Arch`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::host::{self, CodeHost, EXITED};
use crate::layout::{self, ATTN_CHECK, ATTN_STOP, ctx};
pub use crate::rt::Core;
use tm_engine_api::{
    Engine, Exit, Isa, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId, WriteObserver,
};

/// By default a unit is translated when its entry has been reached this many times. (Measured on the first Python
/// run, two runs each: 3 -> 40.2 / 40.4 s, 8 -> 41.4 / 40.6 s, 24 -> 42.7 / 42.4 s.)
pub const HOT: u32 = 64;
/// (2026-11-26) The heat (8 for an arrival by a call, 1 otherwise) from which another vCPU's recipe is taken
/// at an address this vCPU has no unit for (1: at the first arrival, as since 2026-11-23).
const TAKE_HEAT: u64 = 1;

/// A unit is warm at this fraction of the arrivals that make it translated.
const WARM_DIV: u32 = 2;

/// How many arrivals at places that are not yet entries of a translated function are waited for before it is
/// translated again for the first time.
const FIRST_RETRANSLATION: u32 = 1;

/// Size of the dispatcher's table of recently found entries.
const RECENT: usize = 1 << 14;

/// The architectural state of an instruction set's vCPU, and the machine its code runs on.
pub type State<A> = <<A as Arch>::Isa as Isa>::State;
pub type Machine<'m, A> = <<A as Arch>::Isa as Isa>::Machine<'m>;

/// An instruction set, as the dispatcher sees it. What does not depend on the instruction set is the dispatcher's
/// (`TranslatingVcpu`, `World`); what does is here: the state and how its addresses translate, the context block, what
/// happens before a turn, the block interpreter and the reference, and a unit's translation.
pub trait Arch: Sized + Send + Sync + 'static {
    type Isa: Isa;
    /// a vCPU's runtime: the dispatcher's part (`Core`) and the architectural state
    type Rt: std::ops::DerefMut<Target = Core<Self>>;
    /// what a vCPU keeps for the instruction set (its block interpreter)
    type Own;
    /// the runtime functions' operations kept in the world (indexed by translated code)
    type Op: Copy + PartialEq + Send + Sync + 'static;
    /// what a page walk depends on
    type Mode: Clone;
    /// a unit of guest code as found
    type Unit;
    /// a unit's translated function
    type Emitted: Send + Sync;
    /// the plan of a unit's table of entries (for its indirect jumps)
    type Table: Copy + Send + Sync;
    /// where the program counter is in the context block
    const PC: u64;
    /// TLB invalidations reach every processor without an interrupt (AArch64's TLBI): the vCPU that runs one waits
    /// until every other vCPU inside translated code has left it, and each forgets its translations
    const BROADCAST_TLBI: bool = false;
    /// modules may be compiled ahead by other threads, which call each function once with a block whose attention
    /// word is set (a unit then returns at once)
    const COMPILE_AHEAD: bool = false;

    fn new_rt(core: Core<Self>, st: State<Self>) -> Box<Self::Rt>;
    fn state(rt: &Self::Rt) -> &State<Self>;
    fn state_mut(rt: &mut Self::Rt) -> &mut State<Self>;
    fn pc(st: &State<Self>) -> u64;
    /// `cpus`: the machine's processors
    fn new_own(cpus: usize) -> Self::Own;

    fn mode(st: &State<Self>) -> Self::Mode;
    /// the privilege level code runs at
    fn level(st: &State<Self>) -> u8;
    /// whether code at this level is user code
    fn user(level: u8) -> bool;
    /// walk the paging structures for `va`, as the processor does
    fn walk(mode: &Self::Mode, mem: &PhysMem, va: u64, u: Use, user: bool) -> Result<Mapped, ()>;
    /// the same without writing anything (the translating thread's walks)
    fn walk_peek(
        mode: &Self::Mode,
        mem: &PhysMem,
        va: u64,
        u: Use,
        user: bool,
    ) -> Result<Mapped, ()>;
    /// whether translated code can run in this state
    fn translatable(st: &State<Self>) -> bool;

    /// the context block from the architectural state, before translated code runs
    fn to_ctx(v: &mut TranslatingVcpu<Self>);
    /// and back, after
    fn from_ctx(v: &mut TranslatingVcpu<Self>);
    /// the key of the code at `va` as the vCPU sees it now (mutable: the instruction set may remember the translation)
    fn key_at(v: &mut TranslatingVcpu<Self>, va: u64) -> Option<Key>;
    /// what the block interpreter remembers of code pages goes
    fn forget_pages(v: &mut TranslatingVcpu<Self>);
    /// before the turn's code runs (`attn`: what asked for the vCPU's attention)
    fn before(v: &mut TranslatingVcpu<Self>, machine: &mut Machine<'_, Self>, attn: u32) -> Before;
    /// translated code is about to run, and has left
    fn enter(v: &mut TranslatingVcpu<Self>, machine: &mut Machine<'_, Self>);
    fn leave(v: &mut TranslatingVcpu<Self>);
    /// an exception translated code raised is delivered (`None`: there is none)
    fn deliver_pending(
        v: &mut TranslatingVcpu<Self>,
        machine: &mut Machine<'_, Self>,
    ) -> Option<Result<(), Exit>>;
    /// one instruction by the reference
    fn reference(
        v: &mut TranslatingVcpu<Self>,
        machine: &mut Machine<'_, Self>,
    ) -> Result<(), Exit>;
    /// A unit left in front of an instruction that hands the processor to its operating system, which is outside it
    /// (`Platform::user_only`: x86's SYSCALL): its effects on the context block, and the exit it stops with, as
    /// the reference stops for it. None: the reference runs it.
    fn stop_for_system(_v: &mut TranslatingVcpu<Self>, _step: u32) -> Option<Exit> {
        None
    }
    /// A unit left in front of an instruction that changes privilege (`layout::step::SYSCALL`, `SYSRET`): run it on
    /// the context block and the system state, as the short path goes on. False: not here (it faults, an interrupt
    /// may be waiting, ...): the reference runs it.
    fn switch_level(_v: &mut TranslatingVcpu<Self>, _step: u32) -> bool {
        false
    }
    /// About how many bytes what the instruction set keeps for a vCPU holds (for the log).
    fn own_bytes(_own: &Self::Own) -> u64 {
        0
    }
    /// the block interpreter, from the program counter on (`fresh`: the place is known not to be an entry): the
    /// instructions run, whether the last was a call, whether it went straight on, how it ended
    fn run_untranslated(
        v: &mut TranslatingVcpu<Self>,
        machine: &mut Machine<'_, Self>,
        fresh: bool,
    ) -> (u32, bool, bool, Result<(), Exit>);

    /// the unit of the function at `orig` (with the entries `more` besides)
    fn discover(
        snap: &Snap<Self>,
        orig: u64,
        more: &[u64],
        leaves: &dyn Fn(u64) -> bool,
    ) -> Option<Self::Unit>;
    /// a unit's entries, the range of its code, its guest instructions
    fn facts(u: &Self::Unit) -> (Vec<u64>, u64, u64, u32);
    /// the targets the unit calls or jumps to outside itself (sorted), and of those, the ones it calls
    fn callees(u: &Self::Unit) -> (Vec<u64>, std::collections::HashSet<u64>);
    /// the unit's function and the plan of its table of entries
    #[allow(clippy::too_many_arguments)]
    fn lower(
        u: &mut Self::Unit,
        snap: &Snap<Self>,
        level: u8,
        slot: u32,
        tbase: u32,
        cbase: u64,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        op_index: &mut dyn FnMut(Self::Op) -> u32,
        guest64: bool,
    ) -> (Self::Emitted, Option<(Self::Table, Vec<(u32, u32)>)>);
    /// a function's bytes, and whether the host would refuse it
    fn size(e: &Self::Emitted) -> usize;
    fn over(e: &Self::Emitted) -> bool;
    /// the module of some units' functions (function `k` exported as `f<k>`)
    fn module(fns: &[&Self::Emitted], m: crate::wasm::Memories) -> Vec<u8>;
    /// the helper functions' modules, with the table slots they go into
    fn glue_modules(m: crate::wasm::Memories) -> Vec<(u32, Vec<u8>)>;
    /// the runtime functions translated code imports
    fn runtime() -> Vec<host::RtFn>;
}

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
pub type Fast<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Mix>>;

/// What names a unit: where its entry is in physical memory, and the privilege level it runs at. (Not where it is
/// in linear memory: the same code is mapped at different addresses in different processes.)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub pa: u64,
    pub cpl: u8,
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
    /// the slots the installed translation calls or jumps to directly (its recipe's `callees`)
    callees: Vec<u32>,
}

/// A slot that holds no unit (`World::slot_info`): its key's level is no level.
const FREE_SLOT: (Key, u64) = (
    Key {
        pa: 0,
        cpl: u8::MAX,
    },
    0,
);

/// Giving slots back (`design/engine-warm-ja.md`, スロットを返す). A slot is a unit's number for good: other units'
/// code calls it as a constant, and the vCPUs find it by address (their maps, the tables of call targets in linear
/// memory, the table of recent arrivals). So a slot is given back in rounds. Above `RETURN_ABOVE` slots taken, a round
/// takes as candidates the slots no recipe holds or calls, and no job or result names (`World::start_return`). The
/// translations running when it started are waited for (they may call a candidate, and their recipes are not made
/// yet: `World::advance_return`). Then each vCPU, when it looks, keeps a candidate it has installed, is translating,
/// or whose number its installed units call (a veto), and forgets every other (`TranslatingVcpu::return_slots`).
/// Meanwhile a candidate whose key anyone looks up is kept (`World::slot_of`). When every vCPU has looked, the
/// candidates left are free (`World::finish_return`), and new units take them first.
#[derive(Default)]
struct Ret {
    /// the last round started (0: none yet), and whether it goes on: waiting for the translations (`settling`), or
    /// for the vCPUs
    round: u64,
    active: bool,
    settling: bool,
    candidates: HashSet<u32>,
    /// the round each vCPU (by its index) last looked at
    acked: HashMap<usize, u64>,
    /// slots given back, taken first; the next slot never used
    free: Vec<u32>,
    next: u32,
    /// slots given back in all
    returned: u64,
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

/// Before the turn's code runs (the instruction set says).
pub enum Before {
    /// the run returns
    Exit(Exit),
    /// an interrupt was taken: the turn starts again (at a handler: the entry of a function)
    Again,
    /// on to the code at the program counter
    Run,
}

/// What a page walk is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// fetching instructions
    Fetch,
    /// reading data
    Read,
}

/// What a page walk found, as the dispatcher uses it.
#[derive(Clone, Copy, Debug)]
pub struct Mapped {
    /// the physical address of the 4 KiB page
    pub page: u64,
    /// the bytes the mapping the walk ended in maps (4 KiB, or a larger page)
    pub size: u64,
    /// the mapping stays when the address space changes
    pub global: bool,
}

/// What became of the address translation (the instruction set's system semantics say).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    /// every translation, those of global pages too
    All,
    /// every translation but those of global pages (a new address space)
    NonGlobal,
    /// the translation of the page of this address
    Page(u64),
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
    /// Modules built, their bytes, and units taken along by another's translation
    pub modules: u64,
    pub retranslated: u64,
    /// translations made the way another vCPU had made them (the same bytes: compiled once by the host)
    pub adopted: u64,
    /// why translated code came back to the dispatcher (indexed by `layout::why`)
    pub back: [u64; layout::why::COUNT],
    /// of the entries, how many were made on the dispatcher's short path (the next entry found without leaving the
    /// context block)
    pub chained: u64,
    /// turns of the dispatcher's loop, and times the remembered translations were all forgotten
    pub turns: u64,
    /// system calls and returns from them run on the short path (`Arch::switch_level`)
    pub switched: u64,
    /// units dropped because their module was idle (installed again from their recipes if they run again)
    pub idled: u64,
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
    /// While the vCPU is inside translated code: the count of broadcast invalidations it has taken note of.
    /// `u64::MAX` otherwise.
    inside: Arc<Apart>,
}

/// What the vCPUs of one engine share.
pub struct World<A: Arch> {
    space: Arc<dyn host::Space>,
    /// The block the thread that compiles ahead gives the units it calls: its attention word is set, so
    /// every unit returns at once
    compile_ctx: std::sync::OnceLock<u64>,
    /// The glue's modules in the store: (slot, where, bytes)
    glue: Mutex<Vec<(u32, u64, u64)>>,
    /// the next free offset of the arena
    next: Mutex<u64>,
    /// the store of built modules: the next free offset, and the freed places by their size
    store: Mutex<(u64, HashMap<u64, Vec<u64>>)>,
    /// how long a module may go unused before it is dropped (`IDLE_NS` unless told), and when the modules were last
    /// looked at for that
    idle_ns: u64,
    swept: AtomicU64,
    /// when the world last said what it keeps, and the units dropped as idle on all vCPUs
    said: AtomicU64,
    idled: AtomicU64,
    /// modules made and not dropped yet (whoever holds them)
    alive: AtomicU64,
    /// the machine's processors: the threads that hold a module compiled once its bytes are no longer needed
    cpus: usize,
    /// the modules' marks (`host::Mark`): where their words are, the free ones and the last generation of each
    marks_at: u64,
    marks: Mutex<(Vec<u32>, Vec<u32>)>,
    /// modules handed to the threads that compile ahead whose bytes are still in the store
    handed: Mutex<Vec<std::sync::Weak<Stored<A>>>>,
    /// where code has run (the stage marks where it starts its blocks): a translation leaves out what has not
    pub ran: Ran,
    /// arrivals at units' cold places (`why::COLD`), and the translations again they asked for
    cold_exits: AtomicU64,
    cold_asks: AtomicU64,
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
    /// giving slots back (`Ret`); `ret_active`: a round goes on; `ret_round`: the round the vCPUs look at (0: none,
    /// or it waits for the translations); `building`: the round each translation running now started in
    ret: Mutex<Ret>,
    ret_active: std::sync::atomic::AtomicBool,
    ret_round: AtomicU64,
    building: Mutex<Vec<u64>>,
    return_above: u64,
    /// the vector and floating-point operations translated code refers to by index
    pub ops: std::sync::RwLock<Vec<A::Op>>,
    /// How each unit was last translated, by slot: a vCPU that needs the unit translates it the same way, and gets
    /// the same bytes, which the host then compiles only once.
    recipes: Mutex<HashMap<u32, Arc<Recipe<A>>>>,
    /// (2026-11-23) Where the entries of the recipes are (physical address and privilege level): the slot of the
    /// unit. A vCPU that arrives at such an address for the first time takes the recipe at once, instead of
    /// running the code in the block interpreter until it has itself arrived there as often as translating takes.
    /// (Measured, Rust at 8 processors: 10% of the processors' time was in the block interpreter.) An entry here may be
    /// of a recipe that is gone: it is only where to look.
    entry_slots: std::sync::RwLock<HashMap<Key, u32>>,
    /// by slot: what names the unit, and the linear address its code was first seen at
    slot_info: Mutex<Vec<(Key, u64)>>,
    /// by slot: how many recipes the unit has had. A vCPU whose translation is of an older recipe translates the
    /// unit again when it next comes to it, so that all vCPUs come to hold the same code.
    versions: Vec<AtomicU32>,
    /// Translations asked of the thread that translates, and what it made (for the vCPU that asked);
    /// whether that thread runs; the functions known to be functions (as `TranslatingVcpu::known_fn`, for that thread)
    jobs: Mutex<std::collections::VecDeque<Job<A>>>,
    jobs_cv: std::sync::Condvar,
    done: Mutex<Vec<DoneJob<A>>>,
    done_n: AtomicU32,
    /// broadcast TLB invalidations run so far (`Arch::BROADCAST_TLBI`)
    tlbi: AtomicU64,
    offthread: std::sync::atomic::AtomicBool,
    known: Mutex<std::collections::BTreeSet<(u8, u64)>>,
}

/// A unit to translate: its slot, key, original entry, where its code is now, the entries learned.
struct Item {
    slot: u32,
    key: Key,
    orig: u64,
    delta: u64,
    more: Vec<u64>,
}

/// Units to translate into one module, with what the translation reads: the vCPU's state as it was
/// when asked (its paging mode), the RAM, the block written into the code, the table's base.
struct Job<A: Arch> {
    me: usize,
    items: Vec<Item>,
    st: State<A>,
    mem: PhysMem,
    cbase: u64,
    tbase: u32,
}

/// What the thread that translates made of a job: the module (handed to the threads that compile
/// ahead, or not: its word is then set already), its units, each unit's entries as learned, the units that could not
/// be translated (true: too large), the functions found, counts.
struct DoneJob<A: Arch> {
    me: usize,
    flag: u64,
    at: u64,
    len: u64,
    mark: host::Mark,
    handed: bool,
    units: Vec<(u32, Arc<Recipe<A>>, u64)>,
    more: Vec<(u32, Vec<u64>)>,
    failed: Vec<(u32, bool)>,
    known: Vec<(u8, u64)>,
    guest_insns: u64,
    slots: Vec<u32>,
}

/// A built module in the store (the functions of one or more units), held by the recipes of its units.
struct Stored<A: Arch> {
    world: std::sync::Weak<World<A>>,
    at: u64,
    len: u64,
    /// which module it is for the threads that hold it compiled (`host::Mark`)
    mark: host::Mark,
    /// its bytes are still in the store: freed when it goes, or once every processor's thread holds it compiled
    /// (`World::free_handed`)
    kept: AtomicBool,
    /// when a unit of it last ran on some vCPU, or it was installed (`World::now_ns`)
    used: AtomicU64,
    /// idle: its recipes are gone (its room in the store is freed when the last is), and the vCPUs drop their units
    /// of it; a unit that runs again is translated again
    idle: AtomicBool,
}

/// A module none of whose units ran for this long is dropped (`Stored::idle`). Each module cost about four times its
/// bytes (the store's copy, the host's copy and its machine code), and every module was kept for as long as the
/// machine ran: Rust at 8 processors in Chromium kept 1.27 GB of modules, a tab of 10 GiB of which 1.55 was the
/// guest's; Omarchy's desktop 11-12 GiB, most of it code its boot ran once. (2026-11-28: modules let go after 60 s
/// unused, Rust's first build took 221.7 s, 217.6 before: within the runs' spread.)
pub const IDLE_NS: u64 = 60_000_000_000;
/// How often a vCPU looks at what of its units ran, and the world at which modules are idle; how often the world says
/// in the log what it keeps.
const LOOK_NS: u64 = 1_000_000_000;
/// Above this many slots taken, the world gives back those no unit needs (`World::start_return`).
const RETURN_ABOVE: u64 = layout::GLUE_BASE * 3 / 4;
const SWEEP_NS: u64 = 5_000_000_000;
const SAY_NS: u64 = 60_000_000_000;

impl<A: Arch> Drop for Stored<A> {
    fn drop(&mut self) {
        // (nobody can install it any more: its room in the store is free, and the threads let it go)
        if let Some(w) = self.world.upgrade() {
            w.forget_mark(self.mark);
            if self.kept.swap(false, Ordering::SeqCst) {
                w.store_free(self.at, self.len);
            }
            w.alive.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Where code has run, for every instruction set: a bit for the physical address where the stage starts each block it
/// runs (every branch's target, the way on after a branch, the place a call returns to), at a hash of the address. A
/// translation leaves out the places of a function where none has (`unit::discover`'s `ran`). (2^23 bits, 1 MiB: an
/// address that has not run is counted as if it had about as often as there are marks per 8 M, and its code is then
/// translated, as all of a function's was.)
pub struct Ran(Box<[AtomicU64]>);

impl Ran {
    const BITS: u32 = 23;
    fn new() -> Ran {
        Ran((0..1usize << (Self::BITS - 6))
            .map(|_| AtomicU64::new(0))
            .collect())
    }
    fn bit(pa: u64) -> (usize, u64) {
        let h = pa.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - Self::BITS);
        ((h >> 6) as usize, 1 << (h & 63))
    }
    /// Code has run at `pa`.
    pub fn mark(&self, pa: u64) {
        let (w, b) = Self::bit(pa);
        if self.0[w].load(Ordering::Relaxed) & b == 0 {
            self.0[w].fetch_or(b, Ordering::Relaxed);
        }
    }
    /// Whether code has run at `pa` (or at an address with the same hash).
    pub fn has(&self, pa: u64) -> bool {
        let (w, b) = Self::bit(pa);
        self.0[w].load(Ordering::Relaxed) & b != 0
    }
}

/// How many modules can have a mark at once (`host::Mark`; the words are at the start of the arena). A module made
/// when none is free has none.
const MARKS: usize = 1 << 17;

/// The marks a translation holds on the pages it reads, until the unit is installed (the unit then holds its own).
struct Held<A: Arch>(Arc<World<A>>, Vec<u64>, usize);
impl<A: Arch> Drop for Held<A> {
    fn drop(&mut self) {
        for &page in &self.1 {
            self.0.release(self.2, page);
        }
    }
}

/// A unit translated but not yet in a module.
struct Prepared<A: Arch> {
    slot: u32,
    delta: u64,
    out: A::Emitted,
    entries: Vec<u64>,
    table: Option<(A::Table, Vec<(u32, u32)>)>,
    lo: u64,
    hi: u64,
    insns: u32,
    pages: Vec<(u64, u64, u16, u16)>,
    callees: Vec<u32>,
    /// The block written into the code as a constant (0: none)
    cbase: u64,
    /// the bytes of the code (and jump tables) on each of `pages`, as the translation read them (a translation made
    /// by the vCPU itself; the thread that translates hands its copy over separately)
    code: Vec<Vec<u8>>,
    _held: Held<A>,
}

/// A module handed to the thread that compiles ahead, not installed yet: the word that thread sets,
/// where the module is, and its units (slot, recipe,
/// where the code was mapped).
struct PendingModule<A: Arch> {
    flag: u64,
    at: u64,
    len: u64,
    mark: host::Mark,
    units: Vec<(u32, Arc<Recipe<A>>, u64)>,
}

enum Built<A: Arch> {
    /// nothing to put into a module: the unit was taken from another vCPU's recipe (true), or cannot be translated
    Done(bool),
    Fn(Box<Prepared<A>>),
}

/// What, besides the guest's code itself, decides the bytes of a unit.
struct Recipe<A: Arch> {
    /// which recipe of the unit this is (`World::versions`)
    version: u32,
    /// entries learned at run time (targets of indirect jumps, hot addresses inside the function), in order
    more: Vec<u64>,
    /// the unit's entries, in order
    entries: Vec<u64>,
    /// the table of entries by address, if the unit has indirect jumps: its shape and its cells
    table: Option<(A::Table, Vec<(u32, u32)>)>,
    /// What was built from it, for the vCPUs that follow: the module (where it is in the store, its length), the
    /// extent of the code, the pages it is on (page as translated, physical page, first byte of code on it, one
    /// past the last), the slots it calls.
    /// (the module holds the functions of several units; this unit's is `f<index>`, of `size` bytes)
    module: Arc<Stored<A>>,
    index: u32,
    size: u64,
    lo: u64,
    hi: u64,
    pages: Vec<(u64, u64, u16, u16)>,
    insns: u32,
    callees: Vec<u32>,
    /// The vCPU's block written into the code as a constant (0: reached through the global, the same for
    /// every vCPU): a recipe with one is taken only by the vCPU whose block it is
    cbase: u64,
    /// the bytes of code on each page (in the order of `pages`) that the unit was translated from: a vCPU that
    /// takes the recipe looks whether they are still there (no page is kept marked for a recipe alone)
    code: Vec<Vec<u8>>,
}

impl<A: Arch> World<A> {
    fn compile_ctx(&self) -> u64 {
        *self.compile_ctx.get_or_init(|| {
            let at = self.alloc(layout::BLOCK_BYTES, 4096);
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
    /// A module of `wasm`, in the store, with a mark if one is free.
    fn store_module(self: &Arc<Self>, wasm: &[u8]) -> Arc<Stored<A>> {
        let (at, len) = (self.store_alloc(wasm.len() as u64), wasm.len() as u64);
        self.space.store_put(at, wasm);
        let mark = {
            let mut marks = self.marks.lock().unwrap();
            let (free, gens) = &mut *marks;
            free.pop().map_or(host::Mark::default(), |i| {
                // (24 bits of generation, never 0)
                let generation = gens[i as usize] % 0xff_ffff + 1;
                gens[i as usize] = generation;
                let word = (self.marks_at + 4 * i as u64) as u32;
                self.mark_word(word)
                    .store(generation << 8, Ordering::Release);
                host::Mark { word, generation }
            })
        };
        self.alive.fetch_add(1, Ordering::Relaxed);
        Arc::new(Stored {
            world: Arc::downgrade(self),
            at,
            len,
            mark,
            kept: AtomicBool::new(true),
            used: AtomicU64::new(self.space.now_ns()),
            idle: AtomicBool::new(false),
        })
    }

    fn mark_word(&self, word: u32) -> &AtomicU32 {
        // SAFETY: the marks' words are in the arena, in the linear memory, for as long as the world lives
        unsafe { &*(self.space.base().wrapping_add(word as usize) as *const AtomicU32) }
    }

    /// The module of `mark` is gone: its word says so to the threads that hold it, and is free.
    fn forget_mark(&self, mark: host::Mark) {
        if mark.word == 0 {
            return;
        }
        self.mark_word(mark.word).store(0, Ordering::Release);
        let i = (mark.word as u64 - self.marks_at) / 4;
        self.marks.lock().unwrap().0.push(i as u32);
    }

    /// The rooms of the handed modules that every processor's thread holds compiled are freed (their bytes are not
    /// needed again: a thread installs such a module from what it holds).
    fn free_handed(&self) {
        self.handed.lock().unwrap().retain(|m| {
            let Some(m) = m.upgrade() else {
                return false;
            };
            let held = self.mark_word(m.mark.word).load(Ordering::Acquire) & 0xff;
            if (held as usize) < self.cpus {
                return true;
            }
            if m.kept.swap(false, Ordering::SeqCst) {
                self.store_free(m.at, m.len);
            }
            false
        });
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

    /// Drop the modules none of whose units ran for `idle_ns`: their recipes go (at most once every `SWEEP_NS`, by
    /// whichever vCPU comes first).
    fn sweep(&self, now: u64) {
        let last = self.swept.load(Ordering::Relaxed);
        if now.saturating_sub(last) < SWEEP_NS
            || self
                .swept
                .compare_exchange(last, now, Ordering::SeqCst, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let said = self.said.load(Ordering::Relaxed);
        let say = said == 0 || now.saturating_sub(said) >= SAY_NS;
        // what is kept, for the log: the units' bytes of kernel and of user code, and of the idle modules
        let (mut kernel, mut user, mut idle_bytes) = (0u64, 0u64, 0u64);
        let (mut modules, mut idle_modules) = (HashSet::new(), HashSet::new());
        let info = say.then(|| self.slot_info.lock().unwrap().clone());
        let mut recipes = self.recipes.lock().unwrap();
        // (what the recipes themselves hold, for the log: their copies of the guest's code, and their lists)
        let held: u64 = if say {
            recipes
                .values()
                .map(|r| {
                    let v = |n: usize, each: usize| (n * each) as u64;
                    std::mem::size_of::<Recipe<A>>() as u64
                        + r.code.iter().map(|c| c.capacity() as u64 + 24).sum::<u64>()
                        + v(r.more.capacity() + r.entries.capacity(), 8)
                        + v(r.pages.capacity(), 24)
                        + v(r.callees.capacity(), 4)
                        + r.table.as_ref().map_or(0, |(_, c)| v(c.capacity(), 8))
                })
                .sum()
        } else {
            0
        };
        for (&slot, r) in recipes.iter() {
            let m = &r.module;
            if now.saturating_sub(m.used.load(Ordering::Relaxed)) > self.idle_ns {
                m.idle.store(true, Ordering::SeqCst);
            }
            if let Some(info) = &info {
                let is_user = info.get(slot as usize).is_some_and(|(k, _)| A::user(k.cpl));
                if is_user {
                    user += r.size;
                } else {
                    kernel += r.size;
                }
                // (by the module: a place in the store is used again while the module made there lives)
                modules.insert(Arc::as_ptr(m));
                if m.idle.load(Ordering::Relaxed) {
                    idle_bytes += r.size;
                    idle_modules.insert(Arc::as_ptr(m));
                }
            }
        }
        let recipes_len = recipes.len();
        recipes.retain(|_, r| !r.module.idle.load(Ordering::Relaxed));
        drop(recipes);
        self.start_return();
        self.advance_return();
        if say {
            self.said.store(now, Ordering::Relaxed);
            self.space.log(&format!(
                "engine: kept {} modules, {} KiB of units (kernel {} KiB, user {} KiB); idle, dropped now: {} modules, \
                 {} KiB; the store's end at {} MiB; {} units dropped as idle; {} recipes holding {} MiB; the arena's \
                 blocks {} MiB, tables of entries {} MiB; {} modules alive; {} slots of {} taken; the engine's memory \
                 {} MiB; arrivals at places not translated yet {}, translations again for them {}; slots given back {}",
                modules.len(),
                (kernel + user) >> 10,
                kernel >> 10,
                user >> 10,
                idle_modules.len(),
                idle_bytes >> 10,
                self.store.lock().unwrap().0 >> 20,
                self.idled.load(Ordering::Relaxed),
                recipes_len,
                held >> 20,
                self.arena_used[0].load(Ordering::SeqCst) >> 20,
                self.arena_used[1].load(Ordering::SeqCst) >> 20,
                self.alive.load(Ordering::Relaxed),
                self.slots.lock().unwrap().len(),
                layout::GLUE_BASE,
                self.space.memory_bytes() >> 20,
                self.cold_exits.load(Ordering::Relaxed),
                self.cold_asks.load(Ordering::Relaxed),
                self.ret.lock().unwrap().returned
            ));
        }
    }

    /// The slot of the unit with this key, and the address its code is translated at (`va`, if this makes the slot).
    /// (A candidate to give back that is looked up is kept: `Ret`.)
    fn slot_of(&self, key: Key, va: u64) -> (u32, u64) {
        let mut slots = self.slots.lock().unwrap();
        if let Some(&s) = slots.get(&key) {
            if self.ret_active.load(Ordering::SeqCst) {
                self.ret.lock().unwrap().candidates.remove(&s.0);
            }
            return s;
        }
        let slot = {
            let mut r = self.ret.lock().unwrap();
            r.free.pop().unwrap_or_else(|| {
                r.next += 1;
                r.next - 1
            })
        };
        assert!(
            (slot as u64) < layout::GLUE_BASE,
            "more units than there are slots"
        );
        slots.insert(key, (slot, va));
        let mut info = self.slot_info.lock().unwrap();
        if info.len() <= slot as usize {
            info.resize(slot as usize + 1, FREE_SLOT);
        }
        info[slot as usize] = (key, va);
        (slot, va)
    }

    /// The slots a recipe holds or calls, a job or a result names: no round gives them back.
    fn slots_needed(&self) -> HashSet<u32> {
        let mut keep = HashSet::new();
        for (&s, r) in self.recipes.lock().unwrap().iter() {
            keep.insert(s);
            keep.extend(r.callees.iter().copied());
        }
        for j in self.jobs.lock().unwrap().iter() {
            keep.extend(j.items.iter().map(|it| it.slot));
        }
        for d in self.done.lock().unwrap().iter() {
            keep.extend(d.slots.iter().copied());
            for (s, r, _) in &d.units {
                keep.insert(*s);
                keep.extend(r.callees.iter().copied());
            }
        }
        keep
    }

    /// A round of giving slots back starts if more than `return_above` are taken (`Ret`; by the sweep).
    fn start_return(&self) {
        if self.ret_active.load(Ordering::SeqCst)
            || self.slots.lock().unwrap().len() as u64 <= self.return_above
        {
            return;
        }
        let keep = self.slots_needed();
        let slots = self.slots.lock().unwrap();
        let mut r = self.ret.lock().unwrap();
        if r.active {
            return;
        }
        let candidates: HashSet<u32> = slots
            .values()
            .map(|v| v.0)
            .filter(|s| !keep.contains(s))
            .collect();
        if candidates.is_empty() {
            return;
        }
        r.round += 1;
        r.candidates = candidates;
        r.active = true;
        r.settling = true;
        self.ret_active.store(true, Ordering::SeqCst);
    }

    /// Once the translations that were running when the round started are done, the vCPUs look at its candidates
    /// (those a recipe made meanwhile needs are kept).
    fn advance_return(&self) {
        if !self.ret_active.load(Ordering::SeqCst) || self.ret_round.load(Ordering::SeqCst) != 0 {
            return;
        }
        let round = {
            let r = self.ret.lock().unwrap();
            if !r.active || !r.settling {
                return;
            }
            r.round
        };
        if self.building.lock().unwrap().iter().any(|&b| b < round) {
            return;
        }
        let keep = self.slots_needed();
        let mut r = self.ret.lock().unwrap();
        if r.round != round || !r.settling {
            return;
        }
        r.candidates.retain(|s| !keep.contains(s));
        r.settling = false;
        self.ret_round.store(round, Ordering::SeqCst);
    }

    /// Every vCPU has looked at the round: its candidates left are free.
    fn finish_return(&self, round: u64) {
        let keep = self.slots_needed();
        let mut slots = self.slots.lock().unwrap();
        let mut r = self.ret.lock().unwrap();
        let n = self.peers.lock().unwrap().len();
        if r.round != round
            || !r.active
            || r.settling
            || !(0..n).all(|v| r.acked.get(&v) == Some(&round))
        {
            return;
        }
        let freed: HashSet<u32> = r.candidates.drain().filter(|s| !keep.contains(s)).collect();
        slots.retain(|_, v| !freed.contains(&v.0));
        {
            let mut info = self.slot_info.lock().unwrap();
            for &s in &freed {
                info[s as usize] = FREE_SLOT;
                self.versions[s as usize].store(0, Ordering::SeqCst);
            }
        }
        self.entry_slots
            .write()
            .unwrap()
            .retain(|_, s| !freed.contains(s));
        r.returned += freed.len() as u64;
        r.free.extend(freed.iter().copied());
        r.active = false;
        self.ret_round.store(0, Ordering::SeqCst);
        self.ret_active.store(false, Ordering::SeqCst);
        let (taken, free, all) = (slots.len(), r.free.len(), r.returned);
        drop(r);
        drop(slots);
        self.space.log(&format!(
            "engine: round {round} gave back {} slots ({taken} taken, {free} free, {all} given back in all)",
            freed.len()
        ));
    }

    /// The index of an operation in the list translated code refers to.
    fn op_index(&self, op: A::Op) -> u32 {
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
                // its map of generated code for perf, eight processors, a processor in the block interpreter was held, or blocked:
                // which is not known yet. 2^33, and where each processor is in the block interpreter.)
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
    /// The memories the modules of translated code import.
    fn memories(&self) -> crate::wasm::Memories {
        crate::wasm::Memories {
            shared: self.space.shared_memory(),
            guest64: self.space.guest64(),
        }
    }

    pub fn tell(&self, from: Option<usize>, addr: u64, len: u64) {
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
struct Outside<A: Arch>(Arc<World<A>>);

impl<A: Arch> WriteObserver for Outside<A> {
    fn written(&self, addr: u64, len: u64) {
        self.0.tell(None, addr, len);
    }
}

pub struct TranslatingEngine<A: Arch> {
    world: std::sync::OnceLock<Arc<World<A>>>,
    /// makes the space once the size of the RAM is known
    make_space: Mutex<Option<Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>>>,
    hot: u32,
    /// how many processors the machine has (0: not told). What is kept for each processor is sized by it: with 16,
    /// the block interpreter's caches at their full size took 1.2 GiB of the VM's 1.4 GiB of heap, and the VM ran out
    /// of memory while the guest booted (2026-11-23).
    cpus: std::sync::atomic::AtomicUsize,
    /// how long a module may go unused before it is dropped (`World::idle_ns`)
    idle_ns: AtomicU64,
    /// above how many slots taken they are given back (`World::return_above`)
    return_above: AtomicU64,
}

impl<A: Arch> TranslatingEngine<A> {
    /// Tell the engine how many processors the machine has (before the first is made).
    pub fn set_cpus(&self, cpus: usize) {
        self.cpus.store(cpus, Ordering::Relaxed);
    }

    /// How long a module may go unused before it is dropped (before the RAM is made; `IDLE_NS` unless told).
    pub fn set_idle(&self, ns: u64) {
        self.idle_ns.store(ns, Ordering::Relaxed);
    }

    /// Above how many slots taken those no unit needs are given back (before the RAM is made; `RETURN_ABOVE` unless
    /// told: tests make it small, so that slots are given back and taken again often).
    pub fn set_return_above(&self, slots: u64) {
        self.return_above.store(slots, Ordering::Relaxed);
    }

    /// `make_space(ram_bytes)` creates the linear memory (with room for the RAM and the engine's data). A unit is
    /// translated when its entry has been reached `hot` times.
    /// Translate what the vCPUs ask, on the calling thread, for ever (a thread of its own).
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
            // (the round it starts in: a round waits for the translations that started before it, `Ret`)
            let round = world.ret.lock().unwrap().round;
            world.building.lock().unwrap().push(round);
            let done = run_job(&world, &mut *host, job);
            world.done.lock().unwrap().push(done);
            world.done_n.fetch_add(1, Ordering::SeqCst);
            {
                let mut b = world.building.lock().unwrap();
                if let Some(k) = b.iter().position(|&x| x == round) {
                    b.swap_remove(k);
                }
            }
        }
    }

    pub fn new(
        make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>,
        hot: u32,
    ) -> TranslatingEngine<A> {
        TranslatingEngine {
            world: Default::default(),
            make_space: Mutex::new(Some(make_space)),
            hot: hot.max(1),
            cpus: Default::default(),
            idle_ns: AtomicU64::new(IDLE_NS),
            return_above: AtomicU64::new(RETURN_ABOVE),
        }
    }
}

impl<A: Arch> crate::translator::Translator for TranslatingEngine<A> {
    const HOT: u32 = HOT;
    fn make(make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>, hot: u32) -> Self {
        TranslatingEngine::new(make_space, hot)
    }
    fn runtime() -> Vec<host::RtFn> {
        A::runtime()
    }
    fn steps(v: &TranslatingVcpu<A>) -> u64 {
        v.stats.interpreted
    }
    fn report(v: &TranslatingVcpu<A>) -> String {
        v.report()
    }
    fn set_cpus(&self, cpus: usize) {
        TranslatingEngine::set_cpus(self, cpus)
    }
    fn set_idle(&self, ns: u64) {
        TranslatingEngine::set_idle(self, ns)
    }
    fn set_return_above(&self, slots: u64) {
        TranslatingEngine::set_return_above(self, slots)
    }
    fn serve(&self) {
        TranslatingEngine::serve(self)
    }
}

impl<A: Arch> Engine for TranslatingEngine<A> {
    type Isa = A::Isa;
    type Vcpu = TranslatingVcpu<A>;

    fn name(&self) -> &'static str {
        "translate"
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
            // (the marks' words first)
            marks_at: space.arena().0,
            marks: Mutex::new(((1..MARKS as u32).rev().collect(), vec![0; MARKS])),
            next: Mutex::new(space.arena().0 + 4 * MARKS as u64),
            cpus: self.cpus.load(Ordering::Relaxed).max(1),
            handed: Default::default(),
            ran: Ran::new(),
            cold_exits: AtomicU64::new(0),
            cold_asks: AtomicU64::new(0),
            store: Mutex::new((0, HashMap::new())),
            idle_ns: self.idle_ns.load(Ordering::Relaxed),
            swept: AtomicU64::new(0),
            said: AtomicU64::new(0),
            idled: AtomicU64::new(0),
            alive: AtomicU64::new(0),
            arena_used: Default::default(),
            code: (0..top.div_ceil(4096)).map(|_| AtomicU32::new(0)).collect(),
            generation: AtomicU64::new(0),
            code_log: Mutex::new(Vec::new()),
            peers: Mutex::new(Vec::new()),
            slots: Mutex::new(HashMap::new()),
            ret: Default::default(),
            ret_active: Default::default(),
            ret_round: AtomicU64::new(0),
            building: Default::default(),
            return_above: self.return_above.load(Ordering::Relaxed),
            ops: Default::default(),
            recipes: Mutex::new(HashMap::new()),
            entry_slots: Default::default(),
            slot_info: Default::default(),
            versions: (0..layout::MAX_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            holders: Default::default(),
            glue: Default::default(),
            compile_ctx: Default::default(),
            space,
            jobs: Default::default(),
            jobs_cv: Default::default(),
            done: Default::default(),
            done_n: Default::default(),
            tlbi: AtomicU64::new(0),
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
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: State<A>) -> TranslatingVcpu<A> {
        let (map_seen, placements_seen) = (mem.generation(), mem.placements());
        let world = self.world.get().expect("new_ram comes first").clone();
        let mut host = world.space.code_host();
        // this vCPU's block: context, tables, verification words (layout::BLOCK_BYTES)
        let ctx_at = world.alloc(layout::BLOCK_BYTES, 4096);
        world.arena_used[0].fetch_add(layout::BLOCK_BYTES, Ordering::SeqCst);
        host.set_base(ctx_at as u32);
        // The glue goes into every vCPU's table
        {
            let mut glue = world.glue.lock().unwrap();
            if glue.is_empty() {
                for (slot, wasm) in A::glue_modules(world.memories()) {
                    let at = world.store_alloc(wasm.len() as u64);
                    world.space.store_put(at, &wasm);
                    glue.push((slot, at, wasm.len() as u64));
                }
            }
            for &(slot, at, len) in glue.iter() {
                if let Err(e) = host.install(slot, at, len, host::Mark::default()) {
                    panic!("the glue of slot {slot} was not accepted: {e}");
                }
            }
        }
        let (tlb_at, calls_at) = (ctx_at + layout::TLB_OFF, ctx_at + layout::CALLS_OFF);
        let base = world.space.base();
        let written: Arc<Written> = Arc::default();
        let seen = Arc::new(Apart(AtomicU64::new(u64::MAX)));
        let inside = Arc::new(Apart(AtomicU64::new(u64::MAX)));
        let tlbi_seen = world.tlbi.load(Ordering::SeqCst);
        let me = {
            let mut peers = world.peers.lock().unwrap();
            peers.push(Peer {
                written: written.clone(),
                attn: Attn(base.wrapping_add((ctx_at + ctx::ATTN) as usize) as *const AtomicU32),
                seen: seen.clone(),
                inside: inside.clone(),
            });
            peers.len() - 1
        };
        let core = Core {
            mem,
            world: world.clone(),
            me,
            base,
            ctx: ctx_at,
            code_pages: HashMap::new(),
            by_pa: HashMap::new(),
            dirty_units: Vec::new(),
            tlb: [tlb_at, tlb_at + layout::TLB_BYTES],
            calls: [calls_at, calls_at + layout::CALLS_BYTES],
            tbase: host.table_base(),
            tlb_used: [Vec::new(), Vec::new()],
            tlb_used_global: [Vec::new(), Vec::new()],
            tlb_wrote: [
                vec![0u64; world.code.len().div_ceil(64)],
                vec![0u64; world.code.len().div_ceil(64)],
            ],
            tlb_2m: [false; 2],
            tlb_1g: [Vec::new(), Vec::new()],
        };
        let rt = A::new_rt(core, state);
        unsafe {
            *rt.ctx32(ctx::EPOCH) = 1;
            *rt.ctx32(ctx::EPOCH_K) = 1;
        }
        let mut rt = rt;
        rt.tlb_init();
        // (2026-11-24, tried and taken back) Arrivals are counted by each vCPU for itself: with N vCPUs a place is
        // translated after up to N times the arrivals meant, and two thirds of the instructions the block interpreter runs
        // (Rust at 8 processors 2.5 G, Node at 4 1.4 G) are at places whose arrivals are still being counted. Asking
        // each vCPU for 64 / N arrivals (least 4) cut those instructions (Rust -41%, Go -70%) and doubled what is
        // translated (Rust 1.0 -> 1.7 GB of wasm, Node 2.5 -> 5.2 GB): the host's optimizing compiler was busy 94% of
        // the time instead of 82%, and the runs took longer (Rust 189.5/107.2 -> 234.3/113.6 s, Node 197.7/167.3 ->
        // 256.8/196.7 s, Go 235.9/260.2 -> 252.9/255.6 s). What a translation costs the host decides the threshold.
        let hot = self.hot;
        TranslatingVcpu {
            map_seen,
            placements_seen,
            in_use: HashMap::new(),
            looked: 0,
            ret_acked: 0,
            said: 0,
            id,
            hot,
            host,
            world,
            me,
            written,
            seen,
            inside,
            tlbi_seen,
            taken_note: 0,
            rt,
            units: Vec::new(),
            by_key: HashMap::new(),
            known_fn: Default::default(),
            entry_of: Fast::default(),
            heat: Fast::default(),
            at_call: false,
            straight: false,
            written_spare: Vec::new(),
            by_jump: false,
            no_heat: false,
            recent: vec![(1, 0, 0, 0, 0, 0, 0); RECENT],
            own: A::new_own(self.cpus.load(Ordering::Relaxed)),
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

pub struct TranslatingVcpu<A: Arch> {
    /// the guest-physical map's generation and the count of placements last seen (`PhysMem`)
    map_seen: u64,
    placements_seen: u64,
    /// the modules of the units installed here, by slot, and when this vCPU last looked at which of them ran
    in_use: HashMap<u32, std::sync::Weak<Stored<A>>>,
    looked: u64,
    /// the last round of giving slots back this vCPU looked at (`Ret`)
    ret_acked: u64,
    /// when this vCPU last said what it holds
    said: u64,
    id: VcpuId,
    hot: u32,
    /// compiles and calls this vCPU's translated code (it belongs to the vCPU's thread)
    host: Box<dyn CodeHost>,
    world: Arc<World<A>>,
    me: usize,
    /// writes to guest RAM by others, until the dispatcher looks
    written: Arc<Written>,
    seen: Arc<Apart>,
    /// this vCPU's word of broadcast invalidations taken note of (`Peer::inside`), and the count it has caught up
    /// with
    inside: Arc<Apart>,
    tlbi_seen: u64,
    /// the generation of code pages at which the remembered translations were last forgotten
    taken_note: u64,
    pub rt: Box<A::Rt>,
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
    pub entry_of: Fast<Key, (u32, u32)>,
    heat: Fast<Key, u32>,
    /// the program counter is the target of a call (or the start of a handler): the entry of a function
    pub at_call: bool,
    /// the reference has just run an instruction that goes on to the next one: the program counter is not the target of anything,
    /// so it is neither looked up among the entries nor counted
    pub straight: bool,
    written_spare: Vec<(u64, u64)>,
    /// ... and it is the target of a jump out of a function, not of a call
    by_jump: bool,
    /// the reference is running code inside a translated function, from a jump target just learned
    no_heat: bool,
    /// entries found recently, by linear address: (address, privilege level, slot, entry index, verification word,
    /// the unit's translation count when found: the entry indices are those of that translation)
    recent: Vec<(u64, u8, u32, u32, u64, u32, u64)>,
    /// what the instruction set keeps for the vCPU (x86: the block interpreter)
    pub own: A::Own,
    /// interrupts delivered
    pub interrupts: u64,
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
    pub xl_count: u32,
    /// what the next arrival counted by the dispatcher stands for (arrivals the block interpreter did not report)
    pub heat_weight: u32,
    /// units whose translation was too large for the host to compile
    too_big: std::collections::HashSet<u32>,
    /// Units that have become warm (key, where seen), newest last
    warm_q: Vec<(Key, u64)>,
    /// Modules handed to the thread that compiles ahead
    pending: Vec<PendingModule<A>>,
    /// Slots asked of the thread that translates, not reported yet
    inflight: std::collections::HashSet<u32>,
    /// Slots translated again on that thread, whose present translation runs until the new one is
    /// installed
    replacing: std::collections::HashSet<u32>,
    pub stats: Stats,
}

impl<A: Arch> TranslatingVcpu<A> {
    /// The guest's memory, without counting one more holder of it. (The count is one word that every vCPU's thread
    /// would write on every turn of its dispatcher: measured with 16 vCPUs, about half of the dispatcher's time.)
    pub fn mem<'a>(&self) -> &'a PhysMem {
        // SAFETY: the runtime (boxed, never moved) holds the memory for as long as the vCPU exists, and nothing
        // replaces it; the reference is used within one turn of the dispatcher
        unsafe { &*(&self.rt.mem as *const PhysMem) }
    }
    /// The mapping epoch the units of code at privilege level `cpl` are verified in.
    fn epoch_of(&self, cpl: u8) -> u32 {
        unsafe {
            *self.rt.ctx32(if A::user(cpl) {
                ctx::EPOCH
            } else {
                ctx::EPOCH_K
            })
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
        let (mode, user) = (A::mode(A::state(&self.rt)), !kernel);
        for k in 0..n {
            let (va, pa, _, _) = self.units[slot as usize].as_ref().unwrap().pages[k];
            let at = va.wrapping_add(delta);
            let (w, bit) = Self::code_at_bit(at >> 12);
            self.code_at[kernel as usize][w] |= bit;
            if look {
                let l = [Use::Fetch, Use::Read].iter().find_map(|&a| {
                    A::walk(&mode, &self.rt.mem, at, a, user)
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
        let cell = self.rt.ctx + layout::CELLS_OFF + slot as u64 * layout::CELL_BYTES;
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
            callees: Vec::new(),
        }));
        self.by_key.insert(key, slot);
        slot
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
        self.in_use.remove(&slot);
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

    /// Now and then (every `LOOK_NS`): the modules of units that ran since the last look are in use; the units of
    /// modules found idle (or gone) are dropped; and the world looks for idle modules.
    fn look_at_use(&mut self) -> bool {
        let now = self.world.space.now_ns();
        if now.saturating_sub(self.looked) < LOOK_NS {
            return false;
        }
        self.looked = now;
        let mut idle = Vec::new();
        for (&slot, module) in &self.in_use {
            let Some(module) = module.upgrade() else {
                idle.push(slot);
                continue;
            };
            let Some(u) = self.units[slot as usize].as_ref() else {
                continue;
            };
            // SAFETY: the cell is in the vCPU's block, in the linear memory
            let used = unsafe {
                &*(self
                    .rt
                    .base
                    .wrapping_add((u.cell + layout::CELL_USED) as usize)
                    as *const AtomicU8)
            };
            if used.swap(0, Ordering::Relaxed) != 0 {
                module.used.store(now, Ordering::Relaxed);
            } else if module.idle.load(Ordering::Relaxed) {
                idle.push(slot);
            }
        }
        for slot in idle {
            self.kill(slot);
            self.stats.idled += 1;
            self.world.idled.fetch_add(1, Ordering::Relaxed);
        }
        if now.saturating_sub(self.said) >= SAY_NS {
            self.said = now;
            self.world.space.log(&self.holdings());
        }
        self.world.free_handed();
        self.world.sweep(now);
        self.world.advance_return();
        let round = self.world.ret_round.load(Ordering::SeqCst);
        if round != 0 && round != self.ret_acked {
            self.return_slots(round);
        }
        true
    }

    /// This vCPU's look at a round of giving slots back (`Ret`): of the candidates, it keeps those it has installed,
    /// is translating or waits to install, and those its installed units call; it forgets every other.
    fn return_slots(&mut self, round: u64) {
        let candidates: Vec<u32> = {
            let r = self.world.ret.lock().unwrap();
            if r.round != round || r.settling {
                return;
            }
            r.candidates.iter().copied().collect()
        };
        let mut needed: HashSet<u32> = HashSet::new();
        for u in self.units.iter().flatten() {
            if u.translated {
                needed.extend(u.callees.iter().copied());
            }
        }
        for p in &self.pending {
            for (s, r, _) in &p.units {
                needed.insert(*s);
                needed.extend(r.callees.iter().copied());
            }
        }
        let (mut veto, mut gone) = (Vec::new(), HashSet::new());
        for s in candidates {
            let installed = self
                .units
                .get(s as usize)
                .and_then(|u| u.as_ref())
                .is_some_and(|u| u.translated);
            if installed
                || needed.contains(&s)
                || self.inflight.contains(&s)
                || self.replacing.contains(&s)
            {
                veto.push(s);
            } else {
                gone.insert(s);
            }
        }
        self.forget_slots(&gone);
        let all = {
            let mut r = self.world.ret.lock().unwrap();
            if r.round != round || r.settling {
                return;
            }
            for s in &veto {
                r.candidates.remove(s);
            }
            r.acked.insert(self.me, round);
            let n = self.world.peers.lock().unwrap().len();
            (0..n).all(|v| r.acked.get(&v) == Some(&round))
        };
        self.ret_acked = round;
        if all {
            self.world.finish_return(round);
        }
    }

    /// Everything this vCPU knows by these slots goes: their records, the maps from addresses and keys, the tables of
    /// call targets in linear memory, the table of recent arrivals, the pages' lists (none of them is installed).
    fn forget_slots(&mut self, gone: &HashSet<u32>) {
        if gone.is_empty() {
            return;
        }
        for &s in gone {
            if let Some(Some(u)) = self.units.get(s as usize) {
                let cell = u.cell;
                // SAFETY: the cell is in the vCPU's block, in the linear memory
                unsafe {
                    std::ptr::write_bytes(
                        self.rt.base.wrapping_add(cell as usize),
                        0,
                        layout::CELL_BYTES as usize,
                    )
                };
                self.host.clear(s);
            }
            if let Some(u) = self.units.get_mut(s as usize) {
                *u = None;
            }
            self.in_use.remove(&s);
            self.too_big.remove(&s);
        }
        self.by_key.retain(|_, s| !gone.contains(s));
        self.entry_of.retain(|_, e| !gone.contains(&e.0));
        self.rt.by_pa.retain(|_, e| !gone.contains(&e.0));
        self.rt.code_pages.retain(|_, v| {
            v.retain(|e| !gone.contains(&e.0));
            !v.is_empty()
        });
        self.rt.dirty_units.retain(|s| !gone.contains(s));
        self.kernel_nonglobal.retain(|s| !gone.contains(s));
        for r in self.recent.iter_mut() {
            if gone.contains(&r.2) {
                *r = (1, 0, 0, 0, 0, 0, 0);
            }
        }
        // (the tables of call targets: (linear address, table index + 1, delta, ..), CALLS each, for both levels)
        let tbase = self.rt.tbase as u64;
        for t in self.rt.calls {
            let p = self.rt.base.wrapping_add(t as usize) as *mut u64;
            for k in 0..layout::CALLS {
                // SAFETY: the tables are in the vCPU's block, in the linear memory
                unsafe {
                    let idx = *p.add(4 * k + 1);
                    if idx > tbase && gone.contains(&((idx - tbase - 1) as u32)) {
                        std::ptr::write_bytes(p.add(4 * k), 0, 4);
                    }
                }
            }
        }
    }

    /// The processor is idle (its operating system waits for an interrupt): what `look_at_use` does on a dispatcher's
    /// turn, done now, so that translations unused for `idle_ns` are let go while nothing runs. (2026-11-30: a light
    /// machine's vCPU runs only its programs' code, so an idle machine never looked: the machine code of everything
    /// it had run stayed, 110 MiB two minutes after the work in Node.js.) True: it looked (at most once a second),
    /// and the thread should be given back to the page, which lets go of the modules that are gone only then.
    pub fn idle_look(&mut self) -> bool {
        self.look_at_use()
    }

    /// Code has run at physical address `pa` (`Ran`: the stage marks where it starts its blocks).
    pub fn mark_ran(&self, pa: u64) {
        self.world.ran.mark(pa);
    }

    /// What this vCPU holds on the heap, approximately (for the log): its units' records, its maps, what the
    /// instruction set keeps for it.
    fn holdings(&self) -> String {
        fn map<K, V, S>(m: &HashMap<K, V, S>) -> u64 {
            (m.capacity() * (std::mem::size_of::<(K, V)>() + 1)) as u64
        }
        let (mut n, mut units) = (0u64, (self.units.capacity() * 8) as u64);
        for u in self.units.iter().flatten() {
            n += 1;
            units += (std::mem::size_of::<UnitInfo>()
                + u.pages.capacity() * 24
                + (u.entries.capacity() + u.jump_targets.capacity()) * 8
                + u.entry_keys.capacity() * std::mem::size_of::<Key>()) as u64;
        }
        format!(
            "engine: a vCPU holds {n} units in {} MiB; maps: entries {} MiB, heat {} MiB, units by key {} MiB, known \
             entries {} ({} MiB at 48 bytes each); its own {} MiB",
            units >> 20,
            map(&self.entry_of) >> 20,
            map(&self.heat) >> 20,
            map(&self.by_key) >> 20,
            self.known_fn.len(),
            (self.known_fn.len() * 48) >> 20,
            A::own_bytes(&self.own) >> 20
        )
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
        let st = A::state(&self.rt);
        let mode = A::mode(st);
        let user = A::user(A::level(st));
        // (a page of a jump table is data: it is mapped for reading, not for execution)
        let ucpl = u.key.cpl;
        let mut all_global = true;
        // (pages mapped by more than 4 KiB: where, and how much the entry maps)
        let mut large: Vec<(u64, u64)> = Vec::new();
        let ok = u.pages.iter().all(|&(va, pa, _, _)| {
            [Use::Fetch, Use::Read].iter().any(|&a| {
                match A::walk(&mode, &self.rt.mem, va.wrapping_add(delta), a, user) {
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
    /// execution or (a page of a jump table is data) for reading?
    /// (2026-11-23: taking another vCPU's recipe asked for execution only. A unit with a jump table on a data page
    /// could then never be taken: every vCPU translated it for itself, each translation was a newer recipe, and
    /// the others followed it by translating again, without end. `verify` has had this rule since form T.)
    fn page_is_at(&self, va: u64, pa: u64, delta: u64) -> bool {
        let (mode, user) = (
            A::mode(A::state(&self.rt)),
            A::user(A::level(A::state(&self.rt))),
        );
        [Use::Fetch, Use::Read].iter().any(|&a| {
            A::walk(&mode, &self.rt.mem, va.wrapping_add(delta), a, user)
                .is_ok_and(|l| l.page == pa)
        })
    }

    /// Is the address the vCPU has arrived at (`key`, virtual `pc`) an entry of a recipe some vCPU has made? Then:
    /// the unit's slot, and where the unit's code is now relative to where it was translated.
    fn known_elsewhere(&mut self, key: Key, pc: u64) -> Option<(u32, u64)> {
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
        (s == slot).then(|| (s, pc.wrapping_sub(e)))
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
        machine: &mut Machine<'_, A>,
        inside: Option<u64>,
        delta: u64,
    ) -> bool {
        // (a unit that has a translation keeps running it until the new one is installed, which only an
        // installation at once gives: its module is not handed to the compiling thread)
        let was = self.units[slot as usize]
            .as_ref()
            .is_some_and(|u| u.translated);
        // A first translation is asked of the thread that translates; the block interpreter runs the code
        // until the module is installed
        // (a translation again too; the unit's present translation runs until the new one is installed)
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

    /// Ask the thread that translates for the unit of `slot`, with the warm units that would be taken
    /// along (as `followers` chooses them).
    fn ask(&mut self, slot: u32, delta: u64) {
        let mut items = vec![self.item(slot, delta)];
        let cpl = A::level(A::state(&self.rt));
        let mode = A::mode(A::state(&self.rt));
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
            let Ok(l) = A::walk(&mode, &self.rt.mem, va, Use::Fetch, A::user(cpl)) else {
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
            && self.rt.ctx + layout::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let job = Job {
            me: self.me,
            items,
            st: A::state(&self.rt).clone(),
            mem: self.rt.mem.clone(),
            cbase,
            tbase: self.host.table_base(),
        };
        self.world.jobs.lock().unwrap().push_back(job);
        self.world.jobs_cv.notify_one();
    }

    /// Take what the thread that translates made for this vCPU: the modules wait for the threads that
    /// compile ahead as S2's do.
    fn take_done(&mut self) {
        let mine: Vec<DoneJob<A>> = {
            let mut d = self.world.done.lock().unwrap();
            let (m, rest): (Vec<DoneJob<A>>, Vec<DoneJob<A>>) = std::mem::take(&mut *d)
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
                // (a unit translated again keeps its present translation until the new one is installed)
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
                mark: d.mark,
                units: d.units,
            });
        }
    }

    /// A module costs
    /// the host a fixed time whatever is in it, so a translation takes along the units that are warm (called half
    /// as often as makes a unit translated) and mapped here now: they go into the same module.
    fn followers(&mut self, all: &mut Vec<Prepared<A>>, machine: &mut Machine<'_, A>) {
        const MOST: usize = 16;
        const BYTES: usize = 512 << 10;
        let cpl = A::level(A::state(&self.rt));
        let mode = A::mode(A::state(&self.rt));
        let warm = self.hot * 8 / WARM_DIV;
        let mut bytes = A::size(&all[0].out);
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
            let Ok(l) = A::walk(&mode, &self.rt.mem, va, Use::Fetch, A::user(cpl)) else {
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
                bytes += A::size(&p.out);
                all.push(*p);
            }
        }
        if self.warm_q.len() > 8192 {
            self.warm_q.drain(..4096);
        }
    }

    /// One module of the units' functions; each unit's recipe and its installation.
    /// The module is handed to the thread that compiles ahead, if the host has one; the units
    /// are installed when it reports (`install_compiled`), and run by the block interpreter until then.
    fn finish(&mut self, all: Vec<Prepared<A>>, defer: bool) {
        let wasm = module_of(&all, self.world.memories());
        let module = self.world.store_module(&wasm);
        let (at, len, mark) = (module.at, module.len, module.mark);
        self.stats.modules += 1;
        let mut made: Vec<(u32, Arc<Recipe<A>>, u64)> = Vec::with_capacity(all.len());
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
            let size = A::size(&out) as u64;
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
        if defer && A::COMPILE_AHEAD {
            let flag = self.world.alloc(4, 4);
            let block = self.world.compile_ctx();
            if self
                .host
                .precompile(at, len, mark, made.len() as u32, flag as u32, block as u32)
            {
                self.world
                    .handed
                    .lock()
                    .unwrap()
                    .push(Arc::downgrade(&module));
                // (no page is kept marked for a recipe alone: the bytes are compared when the units are installed)
                self.pending.push(PendingModule {
                    flag,
                    at,
                    len,
                    mark,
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
        if let Err(e) = self.host.install_fns(&fns, at, len, mark) {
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

    /// Install the units of the modules the compiling thread has reported.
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
                // (the translation it replaces goes now)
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
            if let Err(e) = self.host.install_fns(&fns, p.at, p.len, p.mark) {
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
        machine: &mut Machine<'_, A>,
        inside: Option<u64>,
        delta: u64,
    ) -> Built<A> {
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
        // mapped elsewhere): the unit is not translated again. The block interpreter runs the code, which reads the page as
        // the guest does (and so has it mapped); the recipe is taken once the page is there.
        if let Some(r) = &recipe
            && (r.cbase == 0 || r.cbase == self.rt.ctx)
            && own.iter().chain(inside.iter()).all(|a| r.more.contains(a))
        {
            let (mode, user) = (
                A::mode(A::state(&self.rt)),
                A::user(A::level(A::state(&self.rt))),
            );
            let unmapped = r
                .pages
                .iter()
                .find(|&&(va, pa, _, _)| !self.page_is_at(va, pa, delta))
                .is_some_and(|&(va, _, _, _)| {
                    A::walk(&mode, &self.rt.mem, va.wrapping_add(delta), Use::Read, user).is_err()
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
        let st = A::state(&self.rt).clone();
        let mem = self.rt.mem.clone();
        let world = self.world.clone();
        let snap = Snap::new(
            &st,
            &mem,
            &world.ran,
            delta,
            Some((self.world.clone(), self.me)),
        );
        let known = &self.known_fn;
        let leaves = |t: u64| {
            t != orig
                && (known.contains(&(key.cpl, t.wrapping_add(delta)))
                    || t < orig
                    || t - orig > 0x1_0000)
        };
        let mut found = A::discover(&snap, orig, &more, &leaves);
        if let Some(a) = inside {
            // (a place inside another function's code is learned only if that function's unit holds it)
            let has = found.as_ref().is_some_and(|u| {
                let (_, lo, hi, _) = A::facts(u);
                (lo..hi).contains(&a)
            });
            if !has {
                return Built::Done(false);
            }
            if !more.contains(&a) {
                more.push(a);
                found = A::discover(&snap, orig, &more, &leaves);
            }
        }
        self.kill(slot);
        self.units[slot as usize].as_mut().unwrap().jump_targets = more;
        let Some(mut unit) = found else {
            return Built::Done(false);
        };
        let cpl = key.cpl;
        let (callees, calls) = A::callees(&unit);
        let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
        for t in callees {
            let now = t.wrapping_add(delta);
            if let Ok(l) = snap.walk(now, Use::Fetch) {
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
        let mut op_index = |op: A::Op| world.op_index(op);
        // the entries are final from here
        let cbase = if self.world.peers.lock().unwrap().len() == 1
            && self.rt.ctx + layout::BLOCK_BYTES < 1 << 31
        {
            self.rt.ctx
        } else {
            0
        };
        let guest64 = self.world.space.guest64();
        let (out, table) = A::lower(
            &mut unit,
            &snap,
            cpl,
            slot,
            tbase,
            cbase,
            &mut slot_for,
            &mut op_index,
            guest64,
        );
        // (V8 compiles no function of more than 7,654,321 bytes: such a function stays with the block interpreter)
        if A::over(&out) || A::size(&out) > 7_000_000 {
            self.too_big.insert(slot);
            return Built::Done(false);
        }
        let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
        callees.sort_unstable();
        let (entries, lo, hi, insns) = A::facts(&unit);
        // the bytes the unit was translated from, as read
        let code = snap.code_kept();
        let (pages, held) = snap.into_parts();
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
            _held: held.expect("kept pages on the vCPU's own thread"),
        }))
    }

    /// Make the unit of `slot` what `r` built (the module is compiled by the host, here alone).
    fn install(&mut self, slot: u32, r: &Recipe<A>, delta: u64) {
        self.install_books(slot, r, delta);
        let fns = vec![(slot, r.index)];
        if let Err(e) = self
            .host
            .install_fns(&fns, r.module.at, r.module.len, r.module.mark)
        {
            panic!("the module of the unit in slot {slot} was rejected: {e}");
        }
    }

    /// Make the unit of `slot` what `r` built, but for handing the module to the host: note where its code and its
    /// entries are. The unit's code is mapped at its original place plus `delta` (checked by the caller).
    fn install_books(&mut self, slot: u32, r: &Recipe<A>, delta: u64) {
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
        u.callees = r.callees.clone();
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
        // (installed: in use, and no longer idle if it was)
        r.module
            .used
            .store(self.world.space.now_ns(), Ordering::Relaxed);
        r.module.idle.store(false, Ordering::Relaxed);
        self.in_use.insert(slot, Arc::downgrade(&r.module));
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
        machine: &mut Machine<'_, A>,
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
        // A large unit waits longer before it is translated again: about as many arrivals as make up for
        // translating and compiling its bytes once more (measured: about 0.04 s per MB of wasm on the vCPU's thread;
        // an arrival that leaves the unit for the block interpreter, about 1.5 microseconds). (The form of unkernel's
        // regions: grown only along an edge taken often, a threshold per KiB of the module.)
        let need = u.retranslate_at.max(u.wasm / 32);
        // A unit above this size is closed: it is not translated again for places learned later (the
        // block interpreter runs from them). (unkernel's regions: one that is full is not grown.)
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

    /// A unit reached a cold place of its function (`why::COLD`, `target` as the unit's code is translated): the place
    /// is remembered, and the unit translated again with it once such arrivals make up for translating it again (its
    /// bytes / 32, as `learn`). Unlike `learn`'s, the wait does not grow each time and a large unit is not closed: a
    /// unit that leaves out code that has not run must take it in once it runs, or the place stays an exit.
    /// (2026-11-29, reverted then: Python's tests 32.4 -> 55.3 s, its interpreter loop's cold places staying exits.)
    fn learn_cold(
        &mut self,
        slot: u32,
        target: u64,
        weight: u32,
        delta: u64,
        machine: &mut Machine<'_, A>,
    ) {
        let u = self.units[slot as usize].as_mut().unwrap();
        if !u.translated || u.entries.contains(&target) {
            return;
        }
        // (the place is not made an entry: the stage, which runs it now, marks it as run, and the translation again
        // follows it as code of the function. As an entry it kept a function reached from here by a conditional tail
        // call from getting a unit of its own: arrivals there ran this unit through the dispatcher. 2026-11-30, a bash
        // loop on unkernel's image: 92% of the runtime's look-ups of call targets, 14% slower.)
        // (every arrival here says the unit's present translation lacks the place: after enough of them the unit is
        // asked for again, whether or not the place was learned before. Waiting for places not learned before kept
        // a place an exit when the translation asked for was one already under way, made without it.)
        u.misses += weight;
        let need = (u.wasm / 32).max(self.hot);
        if u.misses >= need {
            u.misses = 0;
            self.world.cold_asks.fetch_add(1, Ordering::Relaxed);
            self.translate(slot, machine, None, delta);
        }
    }

    /// Before this vCPU uses what it remembers that lets it write pages directly (in translated code, or in the
    /// block interpreter): pages that got code since it last looked are no longer written that way, and the others can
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

    /// Another vCPU ran a broadcast invalidation since this one last looked: its translations go. Returns whether
    /// there was one.
    pub fn tlbi_catch_up(&mut self) -> bool {
        let g = self.world.tlbi.load(Ordering::Acquire);
        if g == self.tlbi_seen {
            return false;
        }
        self.tlbi_seen = g;
        A::forget_pages(self);
        self.flush(Flush::All);
        true
    }

    /// On the way into translated code: the broadcast invalidations so far are caught up with, and the others can
    /// see it. Returns false if one was caught up with now (the unit is to be verified again).
    fn tlbi_enter(&mut self) -> bool {
        let mut none = true;
        loop {
            none &= !self.tlbi_catch_up();
            let g = self.tlbi_seen;
            self.inside.store(g, Ordering::SeqCst);
            if self.world.tlbi.load(Ordering::SeqCst) == g {
                return none;
            }
        }
    }

    /// The runtime, the count of broadcast invalidations run so far and the count this vCPU has caught up with (for
    /// an instruction set's reference, which catches up between instructions).
    pub fn rt_and_tlbi(&mut self) -> (&mut A::Rt, &AtomicU64, &mut u64) {
        (&mut self.rt, &self.world.tlbi, &mut self.tlbi_seen)
    }

    /// This vCPU ran a broadcast invalidation (its own translations are gone already): every other vCPU forgets its
    /// translations before this one goes on; those outside translated code catch up before their next turn.
    pub fn broadcast_tlbi(&mut self) {
        let g = self.world.tlbi.fetch_add(1, Ordering::AcqRel) + 1;
        self.tlbi_seen = g;
        let others: Vec<(Attn, Arc<Apart>)> = self
            .world
            .peers
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(k, _)| *k != self.me)
            .map(|(_, p)| (p.attn, p.inside.clone()))
            .collect();
        for (attn, inside) in others {
            while inside.load(Ordering::SeqCst) < g {
                // SAFETY: the word is in the linear memory, which outlives every vCPU
                unsafe { &*attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
                std::thread::yield_now();
            }
        }
    }

    /// The state, between runs, to read or change in place: its registers (what it assumed about the mapping stays:
    /// the remembered translations of guest pages, its units' checks, the page it last ran code in). For a caller
    /// that tells it of every change of the mapping ([`Self::flush`]), as an operating system outside the processor
    /// does, which gives a program's registers at each entry. (`set_state` drops all that: it may be any state.)
    pub fn state_in_place(&mut self) -> &mut State<A> {
        A::forget_pages(self);
        A::state_mut(&mut self.rt)
    }

    /// The address translation may have changed (`Flush`): the units whose pages it may have moved are verified
    /// again before they run, and the remembered translations of guest pages go.
    pub fn flush(&mut self, f: Flush) {
        match f {
            Flush::Page(va) => {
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
            Flush::NonGlobal => {
                self.move_epoch(false);
                for slot in std::mem::take(&mut self.kernel_nonglobal) {
                    if let Some(u) = self.units[slot as usize].as_ref() {
                        unsafe { *self.cell(u.cell) = 0 };
                    }
                }
                self.rt.tlb_flush_nonglobal();
            }
            Flush::All => {
                self.move_epoch(false);
                self.move_epoch(true);
                self.rt.tlb_flush();
            }
        }
    }

    pub fn attention(&self) -> &AtomicU32 {
        // SAFETY: the word is in the context block, in the linear memory
        unsafe { &*(self.rt.ctx32(ctx::ATTN) as *const AtomicU32) }
    }
}

impl<A: Arch> Vcpu for TranslatingVcpu<A> {
    type Isa = A::Isa;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut Machine<'_, A>) -> Exit {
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
            if A::BROADCAST_TLBI {
                self.tlbi_catch_up();
            }
            // the guest-physical map changed (a frame buffer moved with its BAR), or a device's shared memory was
            // placed or taken away (`PhysMem::placements`): what is remembered of pages goes. Translated code stays:
            // it is found by physical address and its bytes, and code where something was placed was reported
            // written.
            let (map, placed) = (self.rt.mem.generation(), self.rt.mem.placements());
            if map != self.map_seen || placed != self.placements_seen {
                (self.map_seen, self.placements_seen) = (map, placed);
                A::forget_pages(self);
                self.move_epoch(false);
                self.move_epoch(true);
                self.rt.tlb_flush();
            }
            self.drop_written();
            if self.stats.turns & 1023 == 0 {
                self.look_at_use();
            }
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
            match A::before(self, machine, attn) {
                Before::Exit(e) => return e,
                Before::Again => continue,
                Before::Run => {}
            }
            // translated code, if the program counter is an entry of a unit that can run now
            let pc = A::pc(A::state(&self.rt));
            let at_call = std::mem::take(&mut self.at_call);
            let by_jump = std::mem::take(&mut self.by_jump);
            let straight = std::mem::take(&mut self.straight);
            let mut run = None;
            // Arrivals the block interpreter did not report are counted with this one; whether the program counter was seen
            // not to be an entry of a translated unit
            let weight = std::mem::replace(&mut self.heat_weight, 1);
            let xl0 = self.xl_count;
            let mut not_entry = false;
            if !straight
                && A::translatable(A::state(&self.rt))
                && let Some(key) = A::key_at(self, pc)
            {
                // (slot, entry, delta) of the entry at the program counter, if it is one
                let at_entry = |me: &Self| {
                    me.entry_of.get(&key).map(|&(slot, idx)| {
                        (
                            slot,
                            idx,
                            pc.wrapping_sub(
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
                        if at_call && !by_jump && self.known_fn.insert((key.cpl, pc)) {
                            self.world.known.lock().unwrap().insert((key.cpl, pc));
                        }
                        // (2026-11-23) the first arrival here: a recipe another vCPU made is taken at once
                        // (2026-11-24) and again each time the count of arrivals passes a power of two: a recipe
                        // made after this vCPU first arrived was taken only when its own count became hot.
                        // Counted: 13% of the instructions the block interpreter ran in Rust at 8 processors were at
                        // the entries of units another vCPU had a recipe for that could be taken here.
                        let inc = (if at_call { 8 } else { 1 }) * weight;
                        let before0 = self.heat.get(&key).copied().unwrap_or(0);
                        // (2026-11-26, `TAKE_HEAT`): only from that heat on. In Chromium an installation costs
                        // about 3.8 ms (Node: 0.45 ms): `new WebAssembly.Module` validates every byte again.
                        if (before0 == 0 || (before0 + inc).ilog2() > before0.ilog2())
                            && (before0 + inc) as u64 >= TAKE_HEAT
                            && let Some((s, delta)) = self.known_elsewhere(key, pc)
                            && !self.too_big.contains(&s)
                            && self.can_take(s, delta, true)
                            && self.translate(s, machine, None, delta)
                        {
                            run = at_entry(self)
                                .filter(|&(slot, _, delta)| self.verified(slot, delta));
                        }
                        let h = self.heat.entry(key).or_insert(0);
                        let before = *h;
                        *h += (if at_call { 8 } else { 1 }) * weight;
                        // A function that has become warm may be taken along by a translation
                        let warm = self.hot * 8 / WARM_DIV;
                        if at_call && !by_jump && before < warm && *h >= warm && *h < self.hot * 8 {
                            self.warm_q.push((key, pc));
                        }
                        if *h >= self.hot * 8 {
                            self.heat.remove(&key);
                            {
                                // An address that is not the target of a call is, most likely, inside a function
                                // (the head of its hottest loop): it becomes an entry of that function's unit. Only
                                // if no known function contains it is it translated as if a function began there.
                                let outer = (!self.known_fn.contains(&(key.cpl, pc)))
                                    .then(|| {
                                        self.known_fn
                                            .range(
                                                (key.cpl, pc.saturating_sub(0x1_0000))
                                                    ..(key.cpl, pc),
                                            )
                                            .next_back()
                                            .copied()
                                    })
                                    .flatten()
                                    .and_then(|(_, f)| A::key_at(self, f).map(|k| (k, f)));
                                let mut done = false;
                                if let Some((fkey, f)) = outer {
                                    let fslot = self.slot_of(fkey, f);
                                    let u = self.units[fslot as usize].as_ref().unwrap();
                                    let delta = f.wrapping_sub(u.orig);
                                    let inside = pc.wrapping_sub(delta);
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
                                        // (the function's module is being compiled: the address is
                                        // looked at again when it has become hot once more)
                                        done = true;
                                    } else if !u.translated {
                                        done = self.translate(fslot, machine, Some(inside), delta);
                                    }
                                }
                                if !done {
                                    let slot = self.slot_of(key, pc);
                                    let delta = pc.wrapping_sub(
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
            // (a broadcast invalidation caught up with on the way in: the unit is verified again)
            if let (true, Some((slot, _, delta))) = (A::BROADCAST_TLBI, run)
                && !self.tlbi_enter()
                && !self.verified(slot, delta)
                && !self.verify(slot, delta)
            {
                self.inside.store(u64::MAX, Ordering::SeqCst);
                run = None;
            }
            if let Some((mut slot, mut idx, mut delta)) = run {
                {
                    let cell = self.units[slot as usize].as_ref().unwrap().cell;
                    let generation = unsafe { *self.cell(cell + 4) };
                    self.recent[(pc >> 1) as usize & (RECENT - 1)] = (
                        pc,
                        A::level(A::state(&self.rt)),
                        slot,
                        idx,
                        cell,
                        generation,
                        delta,
                    );
                }
                // Pages that got code since this vCPU last looked: what it remembers of them might let it write
                // them directly. While it is inside translated code, the others can see that it has taken note.
                self.take_note();
                A::to_ctx(self);
                A::enter(self, machine);
                let mut cpl = A::level(A::state(&self.rt));
                let mut stopped = None;
                loop {
                    unsafe {
                        *self.rt.ctx32(ctx::ENTRY) = idx;
                        *self.rt.ctx64(ctx::DELTA) = delta;
                    }
                    // Through the function that catches what the glue throws
                    unsafe { *self.rt.ctx32(ctx::ENTER) = self.rt.tbase + slot };
                    let status = self.host.call(layout::GLUE_BASE as u32);
                    self.stats.entries += 1;
                    let reason = if status == EXITED {
                        unsafe { *self.rt.ctx32(ctx::WHY) }
                    } else {
                        layout::why::RETURNED
                    };
                    self.stats.back[reason as usize] += 1;
                    // (2026-11-28) A system call and its return: the privilege changes here, without the reference.
                    // Each went through a full turn of the dispatcher and the reference's decoding of the
                    // instruction: a getppid() took 2.4 us in Chromium, QEMU's TCG 0.68 us.
                    let step = unsafe { *self.rt.ctx32(ctx::STEP) };
                    // (2026-11-28) An operating system outside the processor: the system call is its. It went
                    // through the reference's decoding of the instruction and a walk to it: a getppid() took
                    // 0.84 us, a quarter of it there.
                    if step != 0
                        && unsafe { *self.rt.ctx32(ctx::ATTN) | *self.rt.ctx32(ctx::EXC) } == 0
                    {
                        stopped = A::stop_for_system(self, step);
                        if stopped.is_some() {
                            unsafe { *self.rt.ctx32(ctx::STEP) = 0 };
                            break;
                        }
                    }
                    let switched = matches!(step, layout::step::SYSCALL | layout::step::SYSRET)
                        && unsafe { *self.rt.ctx32(ctx::ATTN) | *self.rt.ctx32(ctx::EXC) } == 0
                        && A::switch_level(self, step);
                    if switched {
                        unsafe { *self.rt.ctx32(ctx::STEP) = 0 };
                        cpl = A::level(A::state(&self.rt));
                        self.stats.switched += 1;
                    }
                    // The short path: the guest function returned (or went to another known entry), nothing asks
                    // for attention, and where it continues is an entry found recently that is still verified.
                    // The context block stays the truth; the architectural state is not rebuilt.
                    let simple = switched
                        || matches!(
                            reason,
                            layout::why::RETURNED
                                | layout::why::INDIRECT_JUMP
                                | layout::why::CALLEE_LEFT
                                | layout::why::NO_UNIT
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
                    let next = unsafe { *self.rt.ctx64(A::PC) };
                    let mut r = self.recent[(next >> 1) as usize & (RECENT - 1)];
                    if r.0 != next || r.1 != cpl || unsafe { *self.cell(r.4 + 4) } != r.5 {
                        // (2026-11-24) The table of recent entries has another address at this place (or the unit
                        // there was translated again): the entry is looked up here, as a full turn does, and the
                        // short path goes on. Leaving for a full turn cost about 2.6 microseconds (the state is
                        // rebuilt and written back, the notes are looked at, the entry is looked up) each time.
                        // Counted, Go at 16 processors: of 400 M ends of the short path, 279 M were for this.
                        // What a full turn does more is left to it: an address that is no entry (the block interpreter
                        // runs it, and it is counted towards a translation), and a unit another vCPU has made a
                        // newer recipe of.
                        let found = A::key_at(self, next)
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
                    if (unsafe { *self.cell(r.4) } != self.epoch_of(r.1)
                        || unsafe { *self.cell64(r.4 + 8) } != r.6)
                        && !self.verify(r.2, r.6)
                    {
                        break;
                    }
                    unsafe {
                        *self.rt.ctx32(ctx::CALLT) = 0;
                        *self.rt.ctx32(ctx::DEPTH) = 0;
                    }
                    (slot, idx, delta) = (r.2, r.3, r.6);
                    self.stats.chained += 1;
                }
                A::leave(self);
                self.seen.store(u64::MAX, Ordering::SeqCst);
                self.inside.store(u64::MAX, Ordering::SeqCst);
                A::from_ctx(self);
                self.no_heat = false;
                if let Some(e) = stopped {
                    return e;
                }
                let mut tail_called = false;
                if unsafe { *self.rt.ctx32(ctx::WHY) } == layout::why::INDIRECT_JUMP {
                    let jslot = unsafe { *self.rt.ctx32(ctx::JSLOT) };
                    // (the unit that jumped left its delta)
                    let d = unsafe { *self.rt.ctx64(ctx::DELTA) };
                    let target = A::pc(A::state(&self.rt)).wrapping_sub(d);
                    if jslot != 0 && self.learn(jslot - 1, target, 1, d, machine) {
                        self.no_heat = true;
                    } else if jslot != 0 {
                        // An indirect jump out of a unit's code is a tail call (a PLT stub's, a call through a
                        // pointer): its target starts a function, and is taken as a call's (a known function, a unit
                        // of its own), not as a place inside the function below it. As such a place it became an
                        // entry of that function's unit, which translated code's look-ups of call targets do not
                        // find: each jump there went through the dispatcher. (2026-11-30, a bash loop on unkernel's
                        // image: 92% of those look-ups, the loop 14% slower, once units held only code that had run.)
                        tail_called = true;
                    }
                }
                // A unit reached a place of its function that had not run when it was translated: the place is the
                // unit's (it counts towards translating the unit again with it, never as a unit of its own), and the
                // stage runs it until then.
                if unsafe { *self.rt.ctx32(ctx::WHY) } == layout::why::COLD {
                    let jslot = unsafe { *self.rt.ctx32(ctx::JSLOT) };
                    let d = unsafe { *self.rt.ctx64(ctx::DELTA) };
                    let pc = A::pc(A::state(&self.rt));
                    let target = pc.wrapping_sub(d);
                    if jslot != 0 && self.units[(jslot - 1) as usize].is_some() {
                        self.world.cold_exits.fetch_add(1, Ordering::Relaxed);
                        // (only these arrivals, from the unit itself, count towards translating it again with the
                        // place; arrivals there from elsewhere make it a unit of its own, or an entry of its function's,
                        // as any address's. Handing those to this unit too kept a function reached by a PLT stub's
                        // jump, which this unit reached by a conditional tail call, from ever getting a unit:
                        // 2026-11-30, a bash loop on unkernel's image, 14% slower)
                        let cpl = A::level(A::state(&self.rt));
                        if !self.known_fn.contains(&(cpl, pc)) {
                            self.learn_cold(jslot - 1, target, 1, d, machine);
                            self.no_heat = true;
                        }
                    }
                }
                if let Some(r) = A::deliver_pending(self, machine) {
                    if let Err(e) = r {
                        return e;
                    }
                    continue;
                }
                self.at_call = unsafe { *self.rt.ctx32(ctx::CALLT) } != 0 || tail_called;
                self.by_jump = unsafe { *self.rt.ctx32(ctx::CALLT) } == 2 && !tail_called;
                if unsafe { *self.rt.ctx32(ctx::STEP) } == 0 {
                    continue;
                }
                // the unit stopped in front of an instruction it does not translate: fall through to the reference
            }

            if run.is_none() {
                // (the block interpreter writes through the remembered translations, as translated code does)
                self.take_note();
                let (n, call, straight, last) =
                    A::run_untranslated(self, machine, not_entry && self.xl_count == xl0);
                self.seen.store(u64::MAX, Ordering::SeqCst);
                if n > 0 {
                    self.at_call = call;
                    self.straight = straight;
                    if let Err(e) = last {
                        return e;
                    }
                    continue;
                }
            }
            if let Err(e) = A::reference(self, machine) {
                return e;
            }
        }
    }

    fn state(&mut self) -> State<A> {
        A::state(&self.rt).clone()
    }
    fn set_state(&mut self, state: &State<A>) {
        *A::state_mut(&mut self.rt) = state.clone();
        A::forget_pages(self);
        // whatever was assumed about the mapping is void
        self.move_epoch(false);
        self.move_epoch(true);
        self.rt.tlb_flush();
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Stop(self.rt.ctx32(ctx::ATTN) as *const AtomicU32))
    }
}

impl<A: Arch> TranslatingVcpu<A> {
    /// What the vCPU did, for the log (counts and the largest units).
    pub fn report(&self) -> String {
        let s = &self.stats;
        let back: Vec<String> = layout::why::NAMES
            .iter()
            .zip(s.back)
            .filter(|(_, k)| *k != 0)
            .map(|(n, k)| format!("{n} {k}"))
            .collect();
        format!(
            "the reference ran {} instructions; {} entries into translated code ({} on the short path, {} system \
             calls and returns there); {} units \
             ({} KiB of wasm, {} translated again, {} taken from another processor's recipe) in {} modules; {} turns \
             of the dispatcher; {} units dropped as idle; back from translated code: {}",
            s.interpreted,
            s.entries,
            s.chained,
            s.switched,
            s.units,
            s.wasm_bytes >> 10,
            s.retranslated,
            s.adopted,
            s.modules,
            s.turns,
            s.idled,
            back.join(", ")
        )
    }
}

/// What a translation reads of guest code and of the tables it follows, each page once as it was then, and which
/// bytes of which pages the unit is made from. On a vCPU's own thread (`marked`) every page is marked as holding code
/// before it is read, so that writes to it are seen from then on; on the thread that translates, pages are read as
/// they are and walked without setting accessed bits, and the bytes are compared when the units are installed.
pub struct Snap<'a, A: Arch> {
    mode: A::Mode,
    user: bool,
    mem: &'a PhysMem,
    ran: &'a Ran,
    /// where the unit's code is mapped now minus where it was found (the unit is read at its original addresses)
    pub delta: u64,
    snaps: std::cell::RefCell<HashMap<u64, Box<[u8; 4096]>>>,
    held: Option<std::cell::RefCell<Held<A>>>,
    pages: std::cell::RefCell<Vec<(u64, u64, u16, u16)>>,
}

impl<'a, A: Arch> Snap<'a, A> {
    fn new(
        st: &State<A>,
        mem: &'a PhysMem,
        ran: &'a Ran,
        delta: u64,
        marked: Option<(Arc<World<A>>, usize)>,
    ) -> Snap<'a, A> {
        Snap {
            mode: A::mode(st),
            user: A::user(A::level(st)),
            mem,
            ran,
            delta,
            snaps: Default::default(),
            held: marked.map(|(w, me)| std::cell::RefCell::new(Held(w, Vec::new(), me))),
            pages: Default::default(),
        }
    }
    /// Whether the unit is user code.
    pub fn user(&self) -> bool {
        self.user
    }
    /// Walk the paging structures for `at` (an address as mapped now).
    pub fn walk(&self, at: u64, u: Use) -> Result<Mapped, ()> {
        if self.held.is_some() {
            A::walk(&self.mode, self.mem, at, u, self.user)
        } else {
            A::walk_peek(&self.mode, self.mem, at, u, self.user)
        }
    }
    /// The bytes of page `pa` are kept (marked as code first on the vCPU's own thread): false if they cannot be.
    fn keep(&self, pa: u64) -> bool {
        match &self.held {
            Some(held) => {
                if self.snaps.borrow().contains_key(&pa) {
                    return true;
                }
                {
                    let h = held.borrow();
                    h.0.protect(h.2, pa);
                }
                held.borrow_mut().1.push(pa);
                let mut b = Box::new([0u8; 4096]);
                if self.mem.read(pa, &mut b[..]).is_err() {
                    return false;
                }
                self.snaps.borrow_mut().insert(pa, b);
                true
            }
            None => {
                let mut s = self.snaps.borrow_mut();
                s.entry(pa).or_insert_with(|| {
                    let mut b = Box::new([0u8; 4096]);
                    let _ = self.mem.read(pa, &mut b[..]);
                    b
                });
                true
            }
        }
    }
    /// Up to `buf.len()` bytes of code at `va` (an original address), from its page and the next: how many, and
    /// the physical pages they are on.
    /// Whether code has run at `va` (an original address): `Ran`.
    pub fn ran(&self, va: u64) -> bool {
        let at = va.wrapping_add(self.delta);
        self.walk(at, Use::Fetch)
            .is_ok_and(|l| self.ran.has(l.page | (at & 0xfff)))
    }
    pub fn code(&self, va: u64, buf: &mut [u8]) -> Option<(usize, u64, Option<u64>)> {
        let at = va.wrapping_add(self.delta);
        let l = self.walk(at, Use::Fetch).ok()?;
        self.mem.locate(l.page, 4096)?;
        if !self.keep(l.page) {
            return None;
        }
        let o = (at & 0xfff) as usize;
        let n0 = (4096 - o).min(buf.len());
        buf[..n0].copy_from_slice(&self.snaps.borrow()[&l.page][o..o + n0]);
        let mut n = n0;
        let mut second = None;
        if n0 < buf.len()
            && let Ok(l2) = self.walk((at & !0xfff).wrapping_add(4096), Use::Fetch)
            && self.mem.locate(l2.page, 4096).is_some()
            && self.keep(l2.page)
        {
            let m = buf.len();
            buf[n0..m].copy_from_slice(&self.snaps.borrow()[&l2.page][..m - n0]);
            n = m;
            second = Some(l2.page);
        }
        Some((n, l.page, second))
    }
    /// The `len` bytes at `va` (read by `code`, on physical page `pa` and the next, `second`) are an instruction of
    /// the unit.
    pub fn took(&self, va: u64, len: u64, pa: u64, second: Option<u64>) -> Option<()> {
        let end = va + len;
        let mut a = va;
        let mut pages = self.pages.borrow_mut();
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
                    let pa = if page == va & !0xfff { pa } else { second? };
                    pages.push((page, pa, first, last));
                }
            }
            a = upto;
        }
        Some(())
    }
    /// The 32-bit word at `va` (an original address), as the unit's code sees it.
    pub fn read32(&self, va: u64) -> Option<u32> {
        let at = va.wrapping_add(self.delta);
        if at & 0xfff > 0xffc {
            return None;
        }
        let l = self.walk(at, Use::Read).ok()?;
        let o = (at & 0xfff) as usize;
        let mut b = [0u8; 4];
        if self.held.is_some() {
            match self.snaps.borrow().get(&l.page) {
                Some(page) => b.copy_from_slice(&page[o..o + 4]),
                None => self.mem.read(l.page | (at & 0xfff), &mut b).ok()?,
            }
        } else {
            self.mem.locate(l.page, 4096)?;
            snap_read(&self.snaps, self.mem, l.page, o, &mut b);
        }
        Some(u32::from_le_bytes(b))
    }
    /// The `len` bytes at `t` (an original address: a table the unit jumps through) are part of what it is made
    /// from: false if some page of them is not RAM.
    pub fn table(&self, t: u64, len: u64) -> bool {
        let (mut a, end) = (t, t + len);
        let mut whole = true;
        let mut pages = self.pages.borrow_mut();
        while a < end {
            let page = a & !0xfff;
            let upto = end.min(page + 4096);
            let (first, last) = ((a - page) as u16, (upto - page) as u16);
            match pages.iter_mut().find(|p| p.0 == page) {
                Some(p) => {
                    p.2 = p.2.min(first);
                    p.3 = p.3.max(last);
                }
                None => match self.walk(page.wrapping_add(self.delta), Use::Read) {
                    Ok(l)
                        if self.mem.locate(l.page, 4096).is_some()
                            && (self.held.is_none() || self.keep(l.page)) =>
                    {
                        pages.push((page, l.page, first, last));
                    }
                    _ => whole = false,
                },
            }
            a = upto;
        }
        whole
    }
    /// The bytes the unit is made from, page by page, as kept (`None` if a page was not).
    fn code_kept(&self) -> Option<Vec<Vec<u8>>> {
        let taken = self.snaps.borrow();
        self.pages
            .borrow()
            .iter()
            .map(|&(_, pa, first, last)| {
                taken
                    .get(&pa)
                    .map(|b| b[first as usize..last as usize].to_vec())
            })
            .collect()
    }
    /// The same, reading what was not read yet.
    fn code_read(&self) -> Vec<Vec<u8>> {
        self.pages
            .borrow()
            .iter()
            .map(|&(_, pa, first, last)| {
                let mut b = vec![0u8; (last - first) as usize];
                snap_read(&self.snaps, self.mem, pa, first as usize, &mut b);
                b
            })
            .collect()
    }
    /// The pages the unit is made from (linear page, physical page, first and end byte), and the marks held.
    fn into_parts(self) -> (Vec<(u64, u64, u16, u16)>, Option<Held<A>>) {
        (self.pages.into_inner(), self.held.map(|h| h.into_inner()))
    }
}

/// The module of some units: their functions in order (function `k` is unit `k`'s).
fn module_of<A: Arch>(all: &[Prepared<A>], m: crate::wasm::Memories) -> Vec<u8> {
    let bodies: Vec<&A::Emitted> = all.iter().map(|p| &p.out).collect();
    A::module(&bodies, m)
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

/// One module of the job's units, made on the thread that translates.
fn run_job<A: Arch>(world: &Arc<World<A>>, host: &mut dyn CodeHost, job: Job<A>) -> DoneJob<A> {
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
        mark: host::Mark::default(),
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
    let wasm = module_of(&all, world.memories());
    let module = world.store_module(&wasm);
    let (at, len, mark) = (module.at, module.len, module.mark);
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
        let size = A::size(&out) as u64;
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
    d.handed = A::COMPILE_AHEAD
        && host.precompile(
            at,
            len,
            mark,
            d.units.len() as u32,
            flag as u32,
            block as u32,
        );
    if d.handed {
        world.handed.lock().unwrap().push(Arc::downgrade(&module));
    } else {
        // (installed at once by the vCPU, as if compiled ahead)
        unsafe { &*(world.space.base().wrapping_add(flag as usize) as *const AtomicU32) }
            .store(1, Ordering::Release);
    }
    (d.flag, d.at, d.len, d.mark) = (flag, at, len, mark);
    d
}

/// `TranslatingVcpu::build` for the thread that translates: the same unit, from copies of the pages taken
/// as they are read (the vCPU compares them with the RAM when it installs the unit, after it has marked the pages).
/// Err: not translated (true: too large for the host), with the entries as learned.
fn build_off<A: Arch>(
    world: &Arc<World<A>>,
    job: &Job<A>,
    it: &Item,
    known_new: &mut Vec<(u8, u64)>,
) -> Result<(Prepared<A>, Vec<Vec<u8>>, Vec<u64>), (bool, Vec<u64>)> {
    let (st, mem, delta, orig, key, slot) = (&job.st, &job.mem, it.delta, it.orig, it.key, it.slot);
    let more: Vec<u64> = it.more.clone();
    let snap = Snap::new(st, mem, &world.ran, delta, None);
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
    let found = A::discover(&snap, orig, &more, &leaves);
    let Some(mut unit) = found else {
        return Err((false, more));
    };
    let cpl = key.cpl;
    let (callees, calls) = A::callees(&unit);
    let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
    for t in callees {
        let now = t.wrapping_add(delta);
        if let Ok(l) = snap.walk(now, Use::Fetch) {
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
    let mut op_index = |op: A::Op| world.op_index(op);
    let guest64 = world.space.guest64();
    let (out, table) = A::lower(
        &mut unit,
        &snap,
        cpl,
        slot,
        job.tbase,
        job.cbase,
        &mut slot_for,
        &mut op_index,
        guest64,
    );
    if A::over(&out) || A::size(&out) > 7_000_000 {
        return Err((true, more));
    }
    let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
    callees.sort_unstable();
    let (entries, lo, hi, insns) = A::facts(&unit);
    // the bytes the unit was translated from, as read
    let code = snap.code_read();
    let (pages, _) = snap.into_parts();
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
