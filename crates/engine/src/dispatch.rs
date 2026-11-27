//! The translating engine's dispatcher, for every instruction set: one guest function becomes one wasm function.
//! The dispatcher counts how often entries are reached, translates hot functions (or takes the translation another
//! vCPU made), verifies a unit before it runs under the current address translation, runs translated code and
//! chains from unit to unit by a short path, forgets units whose code was written, learns the targets of indirect
//! jumps, and runs what is not translated by the instruction set's reference. What is the instruction set's
//! ([`Target`]): its state and runtime, how code addresses translate, decoding, the emitter, the context block, the
//! interrupts, the reference.
//!
//! An instruction set whose TLB invalidations reach every processor without an interrupt (AArch64's TLBI) has them
//! broadcast: the vCPU that runs one waits until every other vCPU inside translated code has left it and forgotten
//! its translations.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tm_engine_api::{Engine, Exit, Isa, Kick, PhysMem, Region, Vcpu, VcpuId, WriteObserver};

use crate::hash::FastMap;
use crate::host::{self, CodeHost, EXITED};
use crate::layout::{
    ATTN_CHECK, ATTN_STOP, BLOCK_BYTES, CALLS_BYTES, CALLS_OFF, CELL_BYTES, CELLS_OFF, MAX_SLOTS,
    TLB_OFF, ctx, why,
};
use crate::rt::Core;
use crate::shape::EntryTable;
use crate::unit::{Flow, Insns, Unit};
use crate::world::{Attn, Key, Outside, Peer, Recipe, Stop, StoreFree, World, Written};

/// By default a unit is translated when its entry has been reached this many times.
pub const HOT: u32 = 64;

/// How many arrivals at places that are not yet entries of a translated function are waited for before it is
/// translated again for the first time.
const FIRST_RETRANSLATION: u32 = 1;

/// Size of the dispatcher's table of recently found entries.
const RECENT: usize = 1 << 14;

pub type State<T> = <<T as Target>::Isa as Isa>::State;
pub type Machine<'m, T> = <<T as Target>::Isa as Isa>::Machine<'m>;
pub type Insn<T> = <<T as Target>::Set as Insns>::Insn;

/// What the instruction set's system semantics said, for the dispatcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// the address translation may have changed (one page, or all): units are verified again before they run, the
    /// remembered translations go; `broadcast`: an invalidation every processor must have seen
    Flush { page: Option<u64>, broadcast: bool },
    /// the interrupts are to be looked at before the next instruction
    Look,
}

/// Before the turn's code runs.
pub enum Before {
    /// the run returns
    Exit(Exit),
    /// an interrupt was taken: the turn starts again (at a handler: the entry of a function)
    Again,
    /// on to the code at the program counter
    Run,
}

/// What a run of the reference did.
pub struct Reference {
    pub result: Result<(), Exit>,
    /// the last instruction was a call: the program counter is the entry of a function
    pub at_call: bool,
    /// the last instruction went straight on to the next one: the program counter is not the target of anything
    pub straight: bool,
    /// instructions run
    pub steps: u32,
    /// a broadcast invalidation was caught up with meanwhile
    pub flushed: bool,
}

/// An instruction set, as the translating engine sees it.
pub trait Target: Sized + 'static {
    type Isa: Isa;
    /// the runtime functions' operations kept in the world (x86's vector and floating-point operations)
    type Op: Copy + PartialEq + Send + Sync + 'static;
    type Set: Insns;
    /// the instruction set's runtime, around the common core
    type Rt: std::ops::DerefMut<Target = Core<Self::Op>>;
    /// a short name, for logs
    const NAME: &'static str;
    /// the context block's word that holds the guest's program counter
    const PC: u64;
    /// instructions are aligned to `1 << PC_SHIFT` (the table of recent entries is indexed by address >> it)
    const PC_SHIFT: u32;
    /// the longest instruction, in bytes
    const MAX_INSN: usize;
    /// TLB invalidations reach every processor without an interrupt
    const BROADCAST_TLBI: bool;

    fn new_rt(core: Core<Self::Op>, state: State<Self>) -> Self::Rt;
    fn state(rt: &Self::Rt) -> &State<Self>;
    fn state_mut(rt: &mut Self::Rt) -> &mut State<Self>;
    fn pc(st: &State<Self>) -> u64;
    /// the privilege level (x86's CPL, AArch64's exception level)
    fn level(st: &State<Self>) -> u8;
    /// the level is the lower one (its own tables of translations and call targets)
    fn user(level: u8) -> bool;
    /// the instructions at a level, as the search for a function's code sees them
    fn set(level: u8) -> Self::Set;
    /// The physical address of the code at `va` now, from the remembered translations if they have it.
    fn code_pa(rt: &mut Self::Rt, va: u64) -> Option<u64>;
    /// The physical address of the code at `va`, by walking the translation now.
    fn walk_code(rt: &Self::Rt, va: u64) -> Option<u64>;
    /// The physical address of data read at `va` (the jump tables of `switch` statements).
    fn walk_data(rt: &Self::Rt, va: u64) -> Option<u64>;
    /// The instruction in `bytes` (fewer than `MAX_INSN` if the next page cannot be read), at `va`.
    fn decode(bytes: &[u8], va: u64) -> Option<Insn<Self>>;
    fn settle_entries(unit: &mut Unit<Insn<Self>>, level: u8);
    /// The module of a unit (see each instruction set's emitter).
    #[allow(clippy::too_many_arguments)]
    fn emit(
        unit: &mut Unit<Insn<Self>>,
        level: u8,
        slot: u32,
        tbase: u32,
        table: Option<EntryTable>,
        shared_memory: bool,
        slot_for: &mut dyn FnMut(u64) -> Option<(u32, u64)>,
        world: &World<Self::Op>,
    ) -> Vec<u8>;
    /// The context block from the architectural state, before translated code runs (the words the dispatcher uses
    /// are cleared by it).
    fn to_ctx(rt: &mut Self::Rt);
    /// The architectural state from the context block, after translated code left.
    fn from_ctx(rt: &mut Self::Rt);
    /// Translated code may run in this state.
    fn translatable(st: &State<Self>) -> bool;
    /// Translated code is about to run on this thread: the runtime functions find this runtime and the machine.
    fn enter(rt: &mut Self::Rt, machine: &mut Machine<'_, Self>);
    fn leave(rt: &mut Self::Rt);
    /// Forget the remembered translations (one page, or all).
    fn flush(rt: &mut Self::Rt, page: Option<u64>);
    /// The start of a turn: activity, interrupts.
    fn before(
        rt: &mut Self::Rt,
        machine: &mut Machine<'_, Self>,
        look: &mut bool,
        said: &mut Vec<Said>,
    ) -> Before;
    /// The exception translated code raised, delivered; None if there is none.
    fn deliver_pending(
        rt: &mut Self::Rt,
        machine: &mut Machine<'_, Self>,
        said: &mut Vec<Said>,
    ) -> Option<Result<(), Exit>>;
    /// Run the instruction at the program counter by the reference (and the next ones while they go straight on,
    /// if the instruction set does so). `attention`: stop when it is set; `tlbi`: the broadcast count and the one
    /// this vCPU has seen, to catch up with before each instruction.
    fn reference(
        rt: &mut Self::Rt,
        machine: &mut Machine<'_, Self>,
        said: &mut Vec<Said>,
        attention: &AtomicU32,
        tlbi: (&AtomicU64, &mut u64),
    ) -> Reference;
    /// The runtime functions its translated code imports, in their order (for a native host).
    fn runtime() -> Vec<crate::host::RtFn>;
    /// With `TM_REFERENCE_STATS`: what to count the instruction at the program counter by (the reference runs it
    /// because a unit stopped in front of it).
    fn left_key(_rt: &mut Self::Rt) -> Option<u32> {
        None
    }
}

/// What the engine did, for measurements.
#[derive(Default, Clone, Debug)]
pub struct Stats {
    /// turns of the dispatcher's loop
    pub turns: u64,
    /// calls into translated code (from the dispatcher), and the units it went on to by the short path
    pub calls: u64,
    pub chained: u64,
    /// why translated code was left, by `why`
    pub exits: [u64; why::COUNT],
    /// runs of the reference, and the instructions it ran
    pub bursts: u64,
    pub steps: u64,
    /// translations: how many, of how many guest instructions, how many bytes of wasm, the time to make them
    /// and the time the host took to compile them (ns)
    pub translations: u64,
    pub insns: u64,
    pub wasm: u64,
    pub translate_ns: u64,
    pub install_ns: u64,
    /// with `TM_REFERENCE_STATS`: the instructions units stopped in front of, by [`Target::left_key`]
    pub left: Option<FastMap<u32, u64>>,
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "turns {}, calls {} (+{} chained), reference: {} runs, {} instructions",
            self.turns, self.calls, self.chained, self.bursts, self.steps
        )?;
        let exits: Vec<String> = (0..why::COUNT)
            .filter(|k| self.exits[*k] != 0)
            .map(|k| format!("{} {}", why::NAMES[k], self.exits[k]))
            .collect();
        writeln!(f, "exits: {}", exits.join(", "))?;
        write!(
            f,
            "translations {} ({} instructions, {} KiB of wasm): {} ms to make, {} ms to compile",
            self.translations,
            self.insns,
            self.wasm >> 10,
            self.translate_ns / 1_000_000,
            self.install_ns / 1_000_000
        )?;
        if let Some(left) = &self.left {
            let mut v: Vec<(&u32, &u64)> = left.iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(*e.1));
            for (i, n) in v.into_iter().take(12) {
                write!(f, "\n  left to the reference: {i:08x} {n}")?;
            }
        }
        Ok(())
    }
}

struct UnitInfo {
    key: Key,
    /// the virtual address of the entry when the unit was made: the unit's code is translated as if it were there,
    /// and runs wherever it is mapped (`ctx::DELTA`)
    orig: u64,
    /// offset of the verification word
    cell: u64,
    /// (virtual page, physical page, first byte of code on the page, one past the last)
    pages: Vec<(u64, u64, u16, u16)>,
    translated: bool,
    lo: u64,
    hi: u64,
    entries: Vec<u64>,
    /// targets of this unit's indirect jumps seen by the dispatcher that are inside it but were not entries
    jump_targets: Vec<u64>,
    misses: u32,
    retranslate_at: u32,
    fresh_targets: u32,
    entry_keys: Vec<Key>,
    version: u32,
    /// this vCPU's table of entries by address: (offset, cells it has room for)
    table: (u64, u64),
}

/// TLB invalidations, broadcast: how many there have been, and for each vCPU the count it holds translations
/// under while it is inside translated code (`u64::MAX` while it is not).
#[derive(Default)]
struct Tlbi {
    count: AtomicU64,
    vcpus: Mutex<Vec<(Attn, Arc<AtomicU64>)>>,
}

pub struct FnEngine<T: Target> {
    world: OnceLock<Arc<World<T::Op>>>,
    /// makes the space once the size of the RAM is known
    #[allow(clippy::type_complexity)]
    make_space: Mutex<Option<Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>>>,
    hot: u32,
    tlbi: Arc<Tlbi>,
}

impl<T: Target> FnEngine<T> {
    /// `make_space(ram_bytes)` creates the linear memory (with room for the RAM and the engine's data). A unit is
    /// translated when its entry has been reached `hot` times.
    pub fn new(
        make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>,
        hot: u32,
    ) -> FnEngine<T> {
        FnEngine {
            world: Default::default(),
            make_space: Mutex::new(Some(make_space)),
            hot: hot.max(1),
            tlbi: Default::default(),
        }
    }
}

impl<T: Target> crate::translator::Translator for FnEngine<T> {
    const HOT: u32 = HOT;
    fn make(make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>, hot: u32) -> Self {
        FnEngine::new(make_space, hot)
    }
    fn runtime() -> Vec<host::RtFn> {
        T::runtime()
    }
    fn steps(v: &FnVcpu<T>) -> u64 {
        v.steps
    }
    fn report(v: &FnVcpu<T>) -> String {
        v.stats.to_string()
    }
}

impl<T: Target> Engine for FnEngine<T> {
    type Isa = T::Isa;
    type Vcpu = FnVcpu<T>;

    fn name(&self) -> &'static str {
        T::NAME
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
            code: (0..top.div_ceil(4096)).map(|_| AtomicU8::new(0)).collect(),
            generation: AtomicU64::new(0),
            code_log: Mutex::new(Vec::new()),
            peers: Mutex::new(Vec::new()),
            slots: Mutex::new(HashMap::new()),
            ops: Default::default(),
            recipes: Mutex::new(HashMap::new()),
            versions: (0..MAX_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            space,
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
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: State<T>) -> FnVcpu<T> {
        let world = self.world.get().expect("new_ram comes first").clone();
        let mut host = world.space.code_host();
        let ctx_at = world.alloc(BLOCK_BYTES, 4096);
        world.arena_used[0].fetch_add(BLOCK_BYTES, Ordering::SeqCst);
        host.set_base(ctx_at as u32);
        let (tlb_at, calls_at) = (ctx_at + TLB_OFF, ctx_at + CALLS_OFF);
        let base = world.space.base();
        let written: Arc<Written> = Arc::default();
        let seen = Arc::new(AtomicU64::new(u64::MAX));
        let attn = Attn(base.wrapping_add((ctx_at + ctx::ATTN) as usize) as *const AtomicU32);
        let me = {
            let mut peers = world.peers.lock().unwrap();
            peers.push(Peer {
                written: written.clone(),
                attn,
                seen: seen.clone(),
            });
            peers.len() - 1
        };
        let inside = Arc::new(AtomicU64::new(u64::MAX));
        self.tlbi.vcpus.lock().unwrap().push((attn, inside.clone()));
        let rt = T::new_rt(
            Core {
                mem,
                world: world.clone(),
                me,
                base,
                ctx: ctx_at,
                code_pages: Default::default(),
                by_pa: Default::default(),
                dirty_units: Vec::new(),
                tlb: crate::tlb::TlbTables::new(base, tlb_at),
                calls: [calls_at, calls_at + CALLS_BYTES],
                tbase: host.table_base(),
            },
            state,
        );
        unsafe { *rt.ctx32(ctx::EPOCH) = 1 };
        FnVcpu {
            id,
            hot: self.hot,
            host,
            world,
            me,
            written,
            seen,
            taken_note: 0,
            map_seen: 0,
            placements_seen: 0,
            tlbi: self.tlbi.clone(),
            tlbi_seen: self.tlbi.count.load(Ordering::SeqCst),
            inside,
            rt: Box::new(rt),
            units: Vec::new(),
            by_key: FastMap::default(),
            known_fn: BTreeSet::new(),
            entry_of: FastMap::default(),
            heat: FastMap::default(),
            said: Vec::new(),
            at_call: false,
            straight: false,
            by_jump: false,
            no_heat: false,
            look: true,
            written_spare: Vec::new(),
            recent: vec![(1, 0, 0, 0, 0, 0, 0); RECENT],
            steps: 0,
            stats: Stats {
                left: std::env::var_os("TM_REFERENCE_STATS").map(|_| FastMap::default()),
                ..Default::default()
            },
        }
    }
}

pub struct FnVcpu<T: Target> {
    id: VcpuId,
    hot: u32,
    host: Box<dyn CodeHost>,
    world: Arc<World<T::Op>>,
    me: usize,
    written: Arc<Written>,
    seen: Arc<AtomicU64>,
    /// the generation of code pages at which the remembered translations were last made safe
    taken_note: u64,
    /// the generation of the guest-physical map the translations were made under
    map_seen: u64,
    /// the regions placed in and taken away from the guest-physical map that this vCPU has seen
    /// (`PhysMem::placements`)
    placements_seen: u64,
    tlbi: Arc<Tlbi>,
    /// the TLBI count this vCPU's translations were last made under
    tlbi_seen: u64,
    /// this vCPU's word in `tlbi.vcpus`
    inside: Arc<AtomicU64>,
    rt: Box<T::Rt>,
    units: Vec<Option<UnitInfo>>,
    by_key: FastMap<Key, u32>,
    /// (privilege level, virtual address) of what is known to be a function entry: the target of a call
    known_fn: BTreeSet<(u8, u64)>,
    /// where translated code can be entered: (slot, entry index), by the key of the address
    entry_of: FastMap<Key, (u32, u32)>,
    heat: FastMap<Key, u32>,
    said: Vec<Said>,
    /// the program counter is the target of a call (or the start of a handler): the entry of a function
    at_call: bool,
    /// the reference has just run an instruction that goes on to the next one: the program counter is not the
    /// target of anything, so it is neither looked up among the entries nor counted
    straight: bool,
    /// ... and it is the target of a jump out of a function, not of a call
    by_jump: bool,
    /// the reference is running code inside a translated function, from a jump target just learned
    no_heat: bool,
    /// the interrupts are to be looked at before the next instruction
    look: bool,
    written_spare: Vec<(u64, u64)>,
    /// entries found recently, by virtual address: (address, level, slot, entry index, verification word, the
    /// unit's translation count when found, delta)
    recent: Vec<(u64, u8, u32, u32, u64, u32, u64)>,
    /// instructions the reference ran (for measurements)
    pub steps: u64,
    pub stats: Stats,
}

impl<T: Target> FnVcpu<T> {
    fn st(&self) -> &State<T> {
        T::state(&self.rt)
    }
    fn epoch(&self) -> u32 {
        unsafe { *self.rt.ctx32(ctx::EPOCH) }
    }
    fn cell64(&self, at: u64) -> *mut u64 {
        self.rt.base.wrapping_add(at as usize) as *mut u64
    }
    fn cell(&self, at: u64) -> *mut u32 {
        self.rt.base.wrapping_add(at as usize) as *mut u32
    }

    /// The remembered translations of one page, or all, are forgotten, and every unit is verified again before it
    /// next runs.
    fn forget_translations(&mut self, page: Option<u64>) {
        unsafe { *self.rt.ctx32(ctx::EPOCH) += 1 };
        T::flush(&mut self.rt, page);
    }

    /// Another vCPU ran a broadcast invalidation since this one last looked: its translations go.
    fn tlbi_catch_up(&mut self) {
        let g = self.tlbi.count.load(Ordering::Acquire);
        if g != self.tlbi_seen {
            self.tlbi_seen = g;
            self.forget_translations(None);
        }
    }

    /// This vCPU ran a broadcast invalidation: every other vCPU forgets its translations before this one goes on
    /// (those outside translated code catch up before their next instruction).
    fn broadcast_tlbi(&mut self) {
        let g = self.tlbi.count.fetch_add(1, Ordering::AcqRel) + 1;
        self.tlbi_seen = g;
        let others: Vec<(Attn, Arc<AtomicU64>)> = self
            .tlbi
            .vcpus
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(k, _)| *k != self.me)
            .map(|(_, v)| (v.0, v.1.clone()))
            .collect();
        for (attn, inside) in others {
            while inside.load(Ordering::SeqCst) < g {
                // SAFETY: the word is in the linear memory, which outlives every vCPU
                unsafe { &*attn.0 }.fetch_or(ATTN_CHECK, Ordering::SeqCst);
                std::thread::yield_now();
            }
        }
    }

    /// The key of the code at `va` under the current translation, if it can be fetched.
    fn key_at(&mut self, va: u64) -> Option<Key> {
        let pa = T::code_pa(&mut self.rt, va)?;
        Some(Key {
            pa,
            cpl: T::level(T::state(&self.rt)),
        })
    }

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
        let cell = self.rt.ctx + CELLS_OFF + slot as u64 * CELL_BYTES;
        self.host.reserve(slot);
        self.units[slot as usize] = Some(UnitInfo {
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
            version: 0,
            table: (0, 0),
        });
        self.by_key.insert(key, slot);
        slot
    }

    /// The context block from the architectural state, before translated code runs.
    fn fill_ctx(&mut self) {
        T::to_ctx(&mut self.rt);
        unsafe {
            for off in [
                ctx::EXC,
                ctx::STEP,
                ctx::DEPTH,
                ctx::CALLT,
                ctx::JSLOT,
                ctx::WHY,
            ] {
                *self.rt.ctx32(off) = 0;
            }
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
            if let Some(v) = self.rt.code_pages.get_mut(&pa) {
                v.retain(|e| e.0 != slot);
                if v.is_empty() {
                    self.rt.code_pages.remove(&pa);
                }
            }
        }
        for k in std::mem::take(&mut u.entry_keys) {
            if self.entry_of.get(&k).is_some_and(|e| e.0 == slot) {
                self.entry_of.remove(&k);
            }
        }
        self.host.clear(slot);
    }

    /// Units whose code was written, by translated code or by anyone else, are dead.
    fn drop_written(&mut self) {
        if self.rt.dirty_units.is_empty() && !self.written.1.load(Ordering::SeqCst) {
            return;
        }
        self.written.1.store(false, Ordering::SeqCst);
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
                {
                    let version = self.units[slot as usize].as_ref().unwrap().version;
                    let mut recipes = self.world.recipes.lock().unwrap();
                    if recipes.get(&slot).is_some_and(|r| r.version <= version) {
                        recipes.remove(&slot);
                    }
                }
                let u = self.units[slot as usize].as_mut().unwrap();
                u.jump_targets.clear();
                u.misses = 0;
                u.retranslate_at = FIRST_RETRANSLATION;
                self.heat.remove(&u.key);
            }
        }
    }

    /// The pages of a unit, translated now with its code at its original place plus `delta`, are where they were.
    fn pages_hold(&self, pages: &[(u64, u64, u16, u16)], delta: u64) -> bool {
        pages.iter().all(|&(va, pa, _, _)| {
            T::walk_code(&self.rt, va.wrapping_add(delta)).is_some_and(|p| p & !0xfff == pa)
        })
    }

    /// Can the unit run under the current translation, with its code at its original place plus `delta`?
    fn verify(&mut self, slot: u32, delta: u64) -> bool {
        let u = self.units[slot as usize].as_ref().unwrap();
        if !u.translated {
            return false;
        }
        let cell = u.cell;
        if self.pages_hold(&u.pages, delta) {
            unsafe {
                *self.cell(cell) = self.epoch();
                *self.cell64(cell + 8) = delta;
            }
            return true;
        }
        false
    }

    /// The unit is verified for the current translation with this delta.
    fn verified(&self, slot: u32, delta: u64) -> bool {
        let cell = self.units[slot as usize].as_ref().unwrap().cell;
        unsafe { *self.cell(cell) == self.epoch() && *self.cell64(cell + 8) == delta }
    }

    /// Translate (or translate again) the function of this slot, whose code is now at its original place plus
    /// `delta`. `inside` (an address as if the code were at its original place): translate only if this address is
    /// inside the function's code; it becomes an entry.
    fn translate(&mut self, slot: u32, inside: Option<u64>, delta: u64) -> bool {
        let (key, orig) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.key, u.orig)
        };
        // How another vCPU translated this unit, if one has: translated the same way, the bytes are the same, and
        // the host compiles them once for all. That is possible when the recipe has every entry this vCPU has
        // learned (and the same code is mapped here); otherwise this vCPU makes a new recipe, with the entries of
        // both.
        let own = self.units[slot as usize]
            .as_ref()
            .unwrap()
            .jump_targets
            .clone();
        let recipe = self.world.recipes.lock().unwrap().get(&slot).cloned();
        if let Some(r) = recipe
            .as_ref()
            .filter(|r| own.iter().chain(inside.iter()).all(|a| r.more.contains(a)))
            && self.pages_hold(&r.pages, delta)
        {
            self.kill(slot);
            self.units[slot as usize].as_mut().unwrap().jump_targets = r.more.clone();
            self.install(slot, r, delta);
            return true;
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
        let level = key.cpl;
        let set = T::set(level);
        // per virtual page: the physical page and the bytes of code on it
        let mut pages: Vec<(u64, u64, u16, u16)> = Vec::new();
        let (world, me) = (self.world.clone(), self.me);
        let rt: &T::Rt = &self.rt;
        let mem = &rt.mem;
        let mut decode = |va: u64| -> Option<Insn<T>> {
            // the instruction's bytes, from its page and, if it does not decode from those, the next
            let mut buf = [0u8; 16];
            let mut read: [(u64, u64); 2] = [(u64::MAX, 0); 2];
            let (mut got, mut a, mut k) = (0usize, va, 0usize);
            let i = loop {
                let page = a & !0xfff;
                let pa_page = match pages.iter().find(|p| p.0 == page) {
                    Some(p) => p.1,
                    None => {
                        let pa_page = T::walk_code(rt, page.wrapping_add(delta))? & !0xfff;
                        // code must be in RAM
                        mem.locate(pa_page, 4096)?;
                        // (before the bytes are read: from now on a write to the page is heard of)
                        world.protect(me, pa_page);
                        pa_page
                    }
                };
                read[k] = (page, pa_page);
                k += 1;
                let take = (T::MAX_INSN - got).min((4096 - (a & 0xfff)) as usize);
                mem.read(pa_page | (a & 0xfff), &mut buf[got..got + take])
                    .ok()?;
                got += take;
                a = a.wrapping_add(take as u64);
                if let Some(i) = T::decode(&buf[..got], va) {
                    break i;
                }
                if got >= T::MAX_INSN || k == read.len() {
                    return None;
                }
            };
            // the bytes of code on each page
            let end = set.next(va, &i);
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
                        let pa = read.iter().find(|r| r.0 == page)?.1;
                        pages.push((page, pa, first, last));
                    }
                }
                a = upto;
            }
            Some(i)
        };
        // (the jump tables of the function: read-only data of the program, read as it is now)
        let mut read32 = |va: u64| -> Option<u32> {
            let at = va.wrapping_add(delta);
            if at & 0xfff > 0xffc {
                return None;
            }
            let pa = T::walk_data(rt, at)?;
            let mut b = [0u8; 4];
            mem.read(pa, &mut b).ok()?;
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
        // (The whole function is taken, not only the code that has run: the units are larger, but they are translated
        // again far less often, and every vCPU's units are the same.)
        let mut found = crate::unit::discover(&set, orig, &more, &mut decode, &leaves, &mut read32);
        if let Some(a) = inside {
            // an instruction found from the entry, or an address between the function's instructions that the
            // search did not reach (it is reached through a jump table) with no known function entry in between
            let has = found.as_ref().is_some_and(|u| (u.lo..u.hi).contains(&a));
            if !has {
                return false;
            }
            if !more.contains(&a) {
                more.push(a);
                found = crate::unit::discover(&set, orig, &more, &mut decode, &leaves, &mut read32);
            }
        }
        drop(decode);
        self.kill(slot);
        self.units[slot as usize].as_mut().unwrap().jump_targets = more;
        let Some(mut unit) = found else {
            return false;
        };
        let shared_memory = self.world.space.shared_memory();
        // direct callees and jump targets outside the function: their slots (one whose entry cannot be fetched now
        // is reached through the dispatcher)
        let mut callees: Vec<u64> = Vec::new();
        let mut calls: std::collections::HashSet<u64> = Default::default();
        for b in &unit.blocks {
            for (a, i) in &b.insns {
                match set.flow(*a, i) {
                    Flow::Call(Some(t)) => {
                        calls.insert(t);
                        callees.push(t);
                    }
                    Flow::Branch(t) | Flow::CondBranch(t) if !unit.index.contains_key(&t) => {
                        callees.push(t)
                    }
                    _ => {}
                }
            }
        }
        callees.sort_unstable();
        callees.dedup();
        // (target as translated -> slot, and the callee's own original entry address)
        let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
        for t in callees {
            let now = t.wrapping_add(delta);
            if let Some(pa) = T::walk_code(&self.rt, now) {
                let s = self.slot_of(Key { pa, cpl: level }, now);
                callee_slots.insert(t, (s, self.units[s as usize].as_ref().unwrap().orig));
                if calls.contains(&t) {
                    self.known_fn.insert((level, now));
                }
            }
        }
        let mut slot_for = |t: u64| callee_slots.get(&t).copied();
        let tbase = self.host.table_base();
        let made = now_ns();
        // the entries are final from here
        T::settle_entries(&mut unit, level);
        let table = unit
            .has_indirect_jump
            .then(|| EntryTable::plan(&unit.entries, unit.lo));
        let wasm = T::emit(
            &mut unit,
            level,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            shared_memory,
            &mut slot_for,
            &self.world,
        );
        // (natively, TM_DUMP_WASM=<directory>: each module built is written there, for inspection)
        #[cfg(not(target_family = "wasm"))]
        {
            static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
            if let Some(dir) = DIR.get_or_init(|| std::env::var_os("TM_DUMP_WASM").map(Into::into))
            {
                let _ = std::fs::write(dir.join(format!("{slot}-{orig:x}.wasm")), &wasm);
            }
        }
        self.stats.translations += 1;
        self.stats.insns += unit.insns as u64;
        self.stats.wasm += wasm.len() as u64;
        self.stats.translate_ns += now_ns() - made;
        // the recipe, with what was built from it, for all vCPUs
        let recipe = {
            let mut recipes = self.world.recipes.lock().unwrap();
            let version = self.world.versions[slot as usize].fetch_add(1, Ordering::SeqCst) + 1;
            let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
            callees.sort_unstable();
            let at = self.world.store_alloc(wasm.len() as u64);
            self.world.space.store_put(at, &wasm);
            let recipe = Arc::new(Recipe {
                version,
                more: self.units[slot as usize]
                    .as_ref()
                    .unwrap()
                    .jump_targets
                    .clone(),
                entries: unit.entries.clone(),
                table,
                wasm: (at, wasm.len() as u64),
                world: Arc::downgrade(&(self.world.clone() as Arc<dyn StoreFree>)),
                lo: unit.lo,
                hi: unit.hi,
                pages,
                insns: unit.insns as u32,
                callees,
            });
            recipes.insert(slot, recipe.clone());
            recipe
        };
        self.install(slot, &recipe, delta);
        true
    }

    /// Make the unit of `slot` what `r` built: hand the module to the host, and note where its code and its
    /// entries are. The unit's code is mapped at its original place plus `delta` (checked by the caller).
    fn install(&mut self, slot: u32, r: &Recipe, delta: u64) {
        let (key, orig) = {
            let u = self.units[slot as usize].as_ref().unwrap();
            (u.key, u.orig)
        };
        for &c in &r.callees {
            self.host.reserve_once(c);
        }
        if let Some((_, cells)) = &r.table {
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
        let compiling = now_ns();
        if let Err(e) = self.host.install(slot, r.wasm.0, r.wasm.1) {
            panic!("the module of the unit at {orig:#x} was rejected: {e}");
        }
        self.stats.install_ns += now_ns() - compiling;
        for &(_, pa, first, last) in &r.pages {
            self.rt
                .code_pages
                .entry(pa)
                .or_default()
                .push((slot, first, last));
        }
        let level = key.cpl;
        let page_of = |va: u64| {
            r.pages
                .iter()
                .find(|p| p.0 == va & !0xfff)
                .map(|p| p.1 | (va & 0xfff))
        };
        let mut entry_keys = Vec::with_capacity(r.entries.len());
        for (k, &e) in r.entries.iter().enumerate() {
            if let Some(pa) = page_of(e) {
                self.entry_of
                    .insert(Key { pa, cpl: level }, (slot, k as u32));
                entry_keys.push(Key { pa, cpl: level });
            }
        }
        self.rt.by_pa.insert((key.pa, key.cpl), (slot, orig));
        let epoch = self.epoch();
        let u = self.units[slot as usize].as_mut().unwrap();
        u.pages = r.pages.clone();
        u.entry_keys = entry_keys;
        u.version = r.version;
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
    }

    /// A unit jumped indirectly to a place inside itself that is not one of its entries. Remember it, and translate
    /// the function again with it as an entry when enough such jumps have been seen. False: the target is not
    /// inside the unit.
    fn learn(&mut self, slot: u32, target: u64, weight: u32, delta: u64) -> bool {
        let u = self.units[slot as usize].as_mut().unwrap();
        if !u.translated || !(u.lo..u.hi).contains(&target) || u.entries.contains(&target) {
            return false;
        }
        if !u.jump_targets.contains(&target) && u.jump_targets.len() < 4096 {
            u.jump_targets.push(target);
            u.fresh_targets += 1;
        }
        u.misses += weight;
        if u.fresh_targets > 0 && u.misses >= u.retranslate_at {
            u.retranslate_at = (u.retranslate_at * 4).min(1 << 20);
            u.fresh_targets = 0;
            self.translate(slot, None, delta);
        }
        true
    }

    /// What the system semantics said.
    fn apply_said(&mut self) {
        let said = std::mem::take(&mut self.said);
        let mut broadcast = false;
        for s in &said {
            match *s {
                Said::Flush { page, broadcast: b } => {
                    self.forget_translations(page);
                    broadcast |= b;
                }
                Said::Look => self.look = true,
            }
        }
        if broadcast && T::BROADCAST_TLBI {
            self.broadcast_tlbi();
        }
        self.said = said;
        self.said.clear();
    }

    fn attention(&self) -> &AtomicU32 {
        // SAFETY: the word is in the context block, in the linear memory
        unsafe { &*(self.rt.ctx32(ctx::ATTN) as *const AtomicU32) }
    }

    /// Run translated code from the program counter if it is an entry of a unit that can run now (or becomes one).
    /// Returns whether translated code ran, and an exit if the run ends.
    fn try_translated(&mut self, machine: &mut Machine<'_, T>) -> Result<bool, Exit> {
        let pc = T::pc(self.st());
        let at_call = std::mem::take(&mut self.at_call);
        let by_jump = std::mem::take(&mut self.by_jump);
        let Some(key) = self.key_at(pc) else {
            return Ok(false);
        };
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
        if let Some((slot, _, delta)) = at_entry(self) {
            let newest = self.world.versions[slot as usize].load(Ordering::SeqCst);
            if self.units[slot as usize].as_ref().unwrap().version != newest {
                self.translate(slot, None, delta);
                self.units[slot as usize].as_mut().unwrap().version = newest;
            }
        }
        let mut run = None;
        match at_entry(self) {
            Some((slot, idx, delta)) => {
                if self.verified(slot, delta) || self.verify(slot, delta) {
                    run = Some((slot, idx, delta));
                }
            }
            None if self.no_heat && !at_call => {}
            None => {
                if at_call && !by_jump {
                    self.known_fn.insert((key.cpl, pc));
                }
                let h = self.heat.entry(key).or_insert(0);
                *h += if at_call { 8 } else { 1 };
                if *h >= self.hot * 8 {
                    self.heat.remove(&key);
                    // An address that is not the target of a call is, most likely, inside a function (the head of
                    // its hottest loop): it becomes an entry of that function's unit. Only if no known function
                    // contains it is it translated as if a function began there.
                    let outer = (!self.known_fn.contains(&(key.cpl, pc)))
                        .then(|| {
                            self.known_fn
                                .range((key.cpl, pc.saturating_sub(0x1_0000))..(key.cpl, pc))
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
                        let inside = pc.wrapping_sub(delta);
                        if u.translated && (u.lo..u.hi).contains(&inside) {
                            self.learn(fslot, inside, self.hot * 8, delta);
                            done = true;
                        } else if !u.translated {
                            done = self.translate(fslot, Some(inside), delta);
                        }
                    }
                    if !done {
                        let slot = self.slot_of(key, pc);
                        let delta =
                            pc.wrapping_sub(self.units[slot as usize].as_ref().unwrap().orig);
                        self.translate(slot, None, delta);
                    }
                    run = at_entry(self).filter(|&(slot, _, delta)| self.verified(slot, delta));
                }
            }
        }
        let Some((mut slot, mut idx, mut delta)) = run else {
            return Ok(false);
        };
        let level = key.cpl;
        {
            let cell = self.units[slot as usize].as_ref().unwrap().cell;
            let generation = unsafe { *self.cell(cell + 4) };
            self.recent[(pc >> T::PC_SHIFT) as usize & (RECENT - 1)] =
                (pc, level, slot, idx, cell, generation, delta);
        }
        // Pages that got code since this vCPU last looked: what it remembers of them might let it write them
        // directly. While it is inside translated code, the others can see that it has taken note.
        loop {
            let g = self.world.generation.load(Ordering::SeqCst);
            if self.taken_note != g {
                let pages: Vec<u64> = self.world.code_log.lock().unwrap()
                    [self.taken_note as usize..g as usize]
                    .to_vec();
                if pages.len() > 64 {
                    self.rt.tlb.flush();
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
        // ... and the broadcast invalidations it has taken note of
        if T::BROADCAST_TLBI {
            loop {
                let g = self.tlbi.count.load(Ordering::SeqCst);
                if g != self.tlbi_seen {
                    self.tlbi_seen = g;
                    self.forget_translations(None);
                }
                self.inside.store(g, Ordering::SeqCst);
                if self.tlbi.count.load(Ordering::SeqCst) == g {
                    break;
                }
            }
            // (an invalidation caught up just now: the unit is verified again)
            if !self.verified(slot, delta) && !self.verify(slot, delta) {
                self.inside.store(u64::MAX, Ordering::SeqCst);
                self.seen.store(u64::MAX, Ordering::SeqCst);
                return Ok(false);
            }
        }
        self.fill_ctx();
        T::enter(&mut self.rt, machine);
        self.stats.calls += 1;
        loop {
            unsafe {
                *self.rt.ctx32(ctx::ENTRY) = idx;
                *self.rt.ctx64(ctx::DELTA) = delta;
            }
            let status = self.host.call(slot);
            let reason = if status == EXITED {
                unsafe { *self.rt.ctx32(ctx::WHY) }
            } else {
                why::RETURNED
            };
            self.stats.exits[(reason as usize).min(why::COUNT - 1)] += 1;
            // The short path: the guest function returned (or went to another known entry), nothing asks for
            // attention, and where it continues is an entry found recently that is still verified.
            let simple = matches!(
                reason,
                why::RETURNED | why::INDIRECT_JUMP | why::CALLEE_LEFT | why::NO_UNIT
            );
            if !simple
                || unsafe {
                    *self.rt.ctx32(ctx::ATTN) | *self.rt.ctx32(ctx::EXC) | *self.rt.ctx32(ctx::STEP)
                } != 0
            {
                break;
            }
            let next = unsafe { *self.rt.ctx64(T::PC) };
            let r = self.recent[(next >> T::PC_SHIFT) as usize & (RECENT - 1)];
            if r.0 != next
                || r.1 != level
                || unsafe { *self.cell(r.4) } != self.epoch()
                || unsafe { *self.cell(r.4 + 4) } != r.5
                || unsafe { *self.cell64(r.4 + 8) } != r.6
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
        T::leave(&mut self.rt);
        self.inside.store(u64::MAX, Ordering::SeqCst);
        self.seen.store(u64::MAX, Ordering::SeqCst);
        T::from_ctx(&mut self.rt);
        self.no_heat = false;
        if unsafe { *self.rt.ctx32(ctx::WHY) } == why::INDIRECT_JUMP {
            let jslot = unsafe { *self.rt.ctx32(ctx::JSLOT) };
            // (the unit that jumped left its delta)
            let d = unsafe { *self.rt.ctx64(ctx::DELTA) };
            let target = T::pc(self.st()).wrapping_sub(d);
            if jslot != 0 && self.learn(jslot - 1, target, 1, d) {
                self.no_heat = true;
            }
        }
        if let Some(r) = T::deliver_pending(&mut self.rt, machine, &mut self.said) {
            self.apply_said();
            self.at_call = true;
            r?;
            return Ok(true);
        }
        let callt = unsafe { *self.rt.ctx32(ctx::CALLT) };
        self.at_call = callt != 0;
        self.by_jump = callt == 2;
        // (the unit stopped in front of an instruction it does not translate: the reference runs it next)
        self.straight = unsafe { *self.rt.ctx32(ctx::STEP) } != 0;
        if self.straight
            && self.stats.left.is_some()
            && let Some(k) = T::left_key(&mut self.rt)
        {
            *self.stats.left.as_mut().unwrap().entry(k).or_default() += 1;
        }
        Ok(true)
    }
}

/// A clock for the counts' times: none in the browser build (`std::time` is not there), which counts no time.
fn now_ns() -> u64 {
    #[cfg(not(target_family = "wasm"))]
    {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_nanos() as u64
    }
    #[cfg(target_family = "wasm")]
    {
        0
    }
}

impl<T: Target> Vcpu for FnVcpu<T> {
    type Isa = T::Isa;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut Machine<'_, T>) -> Exit {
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
            if attn & ATTN_CHECK != 0 {
                self.look = true;
            }
            if T::BROADCAST_TLBI {
                self.tlbi_catch_up();
            }
            // the guest-physical map changed (a frame buffer moved with its BAR): the translations' host places go
            let map = self.rt.mem.generation();
            if map != self.map_seen {
                self.map_seen = map;
                self.forget_translations(None);
            }
            // (a device's shared memory placed or taken away: only what is remembered of pages goes; code there was
            // reported written)
            let placements = self.rt.mem.placements();
            if placements != self.placements_seen {
                self.placements_seen = placements;
                T::flush(&mut self.rt, None);
            }
            self.drop_written();
            let before = T::before(&mut self.rt, machine, &mut self.look, &mut self.said);
            self.apply_said();
            match before {
                Before::Exit(e) => return e,
                Before::Again => {
                    self.at_call = true;
                    self.straight = false;
                    continue;
                }
                Before::Run => {}
            }

            // translated code, if the program counter is an entry of a unit that can run now
            let straight = std::mem::take(&mut self.straight);
            if !straight && T::translatable(self.st()) {
                match self.try_translated(machine) {
                    Err(e) => return e,
                    // (a unit that stopped in front of an instruction it leaves to the reference: that runs next)
                    Ok(true) if !self.straight => continue,
                    Ok(_) => {}
                }
            }

            // the reference
            let mut tlbi_seen = self.tlbi_seen;
            let attention = self.attention() as *const AtomicU32;
            let r = T::reference(
                &mut self.rt,
                machine,
                &mut self.said,
                // SAFETY: the word is in the linear memory
                unsafe { &*attention },
                (&self.tlbi.count, &mut tlbi_seen),
            );
            self.tlbi_seen = tlbi_seen;
            if r.flushed {
                self.forget_translations(None);
            }
            self.steps += r.steps as u64;
            self.stats.steps += r.steps as u64;
            self.stats.bursts += 1;
            self.at_call = r.at_call;
            self.straight = r.straight;
            self.apply_said();
            if let Err(e) = r.result {
                return e;
            }
        }
    }

    fn state(&mut self) -> State<T> {
        T::state(&self.rt).clone()
    }
    fn set_state(&mut self, state: &State<T>) {
        *T::state_mut(&mut self.rt) = state.clone();
        // whatever was assumed about the translation is void
        self.forget_translations(None);
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Stop(self.rt.ctx32(ctx::ATTN) as *const AtomicU32))
    }
}
