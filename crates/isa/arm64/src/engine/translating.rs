//! The translating engine (arm64): one guest function becomes one wasm function, as x86's
//! (`tm_isa_x86_64::engine`), whose dispatcher this follows. Code that has not run often enough, and the
//! instructions units leave to the reference (system instructions, floating point and SIMD for now), run by the
//! reference meaning (`crate::step`) on the reference's remembered translations ([`super::tlb`]).
//!
//! What arm64 adds: a TLBI reaches every processor without an interrupt (the architecture broadcasts it), so the
//! vCPU that runs one waits until every other vCPU inside translated code has left it and forgotten its
//! translations.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tm_engine::hash::FastMap;
use tm_engine::host::{self, CodeHost, EXITED};
use tm_engine::world::{Attn, Key, Outside, Peer, Recipe, Stop, StoreFree, Written};
use tm_engine_api::{Engine, Exit, Kick, PhysMem, Region, Vcpu, VcpuId, WriteObserver};

use super::emit;
use super::rt::{self, ATTN_CHECK, ATTN_STOP, NoMachine, Runtime, World, ctx};
use super::tlb::Tlb;
use super::unit;
use crate::arch::{Activity, ArchState};
use crate::exc::{self, Kind as ExcKind};
use crate::mem::Memory;
use crate::mmu::{Access, translate};
use crate::step::{Step, SysEffect, step_checking};
use crate::sys::{self, Interrupts};
use crate::{Arm64, Platform};

/// By default a unit is translated when its entry has been reached this many times.
pub const HOT: u32 = 64;

/// How many arrivals at places that are not yet entries of a translated function are waited for before it is
/// translated again for the first time.
const FIRST_RETRANSLATION: u32 = 1;

/// Size of the dispatcher's table of recently found entries.
const RECENT: usize = 1 << 14;

/// Most instructions the reference runs in a row while they go straight on.
const BURST: u32 = 256;

/// What the engine did, for measurements.
#[derive(Default, Clone, Debug)]
pub struct Stats {
    /// turns of the dispatcher's loop
    pub turns: u64,
    /// calls into translated code (from the dispatcher), and the units it went on to by the short path
    pub calls: u64,
    pub chained: u64,
    /// why translated code was left, by `rt::why`
    pub exits: [u64; rt::why::COUNT],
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
    /// with `TM_REFERENCE_STATS`: the instructions units stopped in front of, by encoding (registers cleared)
    pub left: Option<FastMap<u32, u64>>,
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "turns {}, calls {} (+{} chained), reference: {} runs, {} instructions",
            self.turns, self.calls, self.chained, self.bursts, self.steps
        )?;
        let exits: Vec<String> = (0..rt::why::COUNT)
            .filter(|k| self.exits[*k] != 0)
            .map(|k| format!("{} {}", rt::why::NAMES[k], self.exits[k]))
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
            let mut v: Vec<(u32, u64)> = left.iter().map(|(k, n)| (*k, *n)).collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            for (i, n) in v.iter().take(25) {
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

pub struct FnEngine {
    world: OnceLock<Arc<World>>,
    /// makes the space once the size of the RAM is known
    #[allow(clippy::type_complexity)]
    make_space: Mutex<Option<Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>>>,
    hot: u32,
    tlbi: Arc<Tlbi>,
}

impl FnEngine {
    /// `make_space(ram_bytes)` creates the linear memory (with room for the RAM and the engine's data). A unit is
    /// translated when its entry has been reached `hot` times.
    pub fn new(
        make_space: Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>,
        hot: u32,
    ) -> FnEngine {
        FnEngine {
            world: Default::default(),
            make_space: Mutex::new(Some(make_space)),
            hot: hot.max(1),
            tlbi: Default::default(),
        }
    }
}

impl Engine for FnEngine {
    type Isa = Arm64;
    type Vcpu = FnVcpu;

    fn name(&self) -> &'static str {
        "arm64-fn"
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
            versions: (0..rt::MAX_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            space,
        });
        // SAFETY: the space has `bytes` at `ram_at`, lives as long as the engine, and is only reached through raw
        // pointers and atomics
        let mem = unsafe {
            PhysMem::from_raw(
                world
                    .space
                    .base()
                    .wrapping_add(world.space.ram_at() as usize),
                bytes,
                regions,
                Some(Arc::new(Outside(world.clone())) as Arc<dyn WriteObserver>),
            )
        };
        assert!(self.world.set(world).is_ok());
        mem
    }

    /// (To be called on the thread that will run the vCPU: the code host belongs to the thread.)
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: ArchState) -> FnVcpu {
        let world = self.world.get().expect("new_ram comes first").clone();
        let mut host = world.space.code_host();
        let ctx_at = world.alloc(rt::BLOCK_BYTES, 4096);
        world.arena_used[0].fetch_add(rt::BLOCK_BYTES, Ordering::SeqCst);
        host.set_base(ctx_at as u32);
        let (tlb_at, calls_at) = (ctx_at + rt::TLB_OFF, ctx_at + rt::CALLS_OFF);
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
        let rt = Box::new(Runtime {
            core: tm_engine::rt::Core {
                mem,
                world: world.clone(),
                me,
                base,
                ctx: ctx_at,
                code_pages: Default::default(),
                by_pa: Default::default(),
                dirty_units: Vec::new(),
                tlb: tm_engine::tlb::TlbTables::new(base, tlb_at),
                calls: [calls_at, calls_at + rt::CALLS_BYTES],
                tbase: host.table_base(),
            },
            st: state,
            machine: std::ptr::null_mut::<NoMachine>() as *mut dyn Platform,
            pending: None,
            ref_tlb: Tlb::default(),
        });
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
            tlbi: self.tlbi.clone(),
            tlbi_seen: self.tlbi.count.load(Ordering::SeqCst),
            inside,
            rt,
            units: Vec::new(),
            by_key: FastMap::default(),
            known_fn: BTreeSet::new(),
            entry_of: FastMap::default(),
            heat: FastMap::default(),
            effects: Vec::new(),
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

pub struct FnVcpu {
    id: VcpuId,
    hot: u32,
    host: Box<dyn CodeHost>,
    world: Arc<World>,
    me: usize,
    written: Arc<Written>,
    seen: Arc<AtomicU64>,
    /// the generation of code pages at which the remembered translations were last made safe
    taken_note: u64,
    /// the generation of the guest-physical map the translations were made under
    map_seen: u64,
    tlbi: Arc<Tlbi>,
    /// the TLBI count this vCPU's translations were last made under
    tlbi_seen: u64,
    /// this vCPU's word in `tlbi.vcpus`
    inside: Arc<AtomicU64>,
    rt: Box<Runtime>,
    units: Vec<Option<UnitInfo>>,
    by_key: FastMap<Key, u32>,
    /// (exception level, virtual address) of what is known to be a function entry: the target of a call
    known_fn: BTreeSet<(u8, u64)>,
    /// where translated code can be entered: (slot, entry index), by the key of the address
    entry_of: FastMap<Key, (u32, u32)>,
    heat: FastMap<Key, u32>,
    effects: Vec<SysEffect>,
    /// the PC is the target of a call (or the start of a handler): the entry of a function
    at_call: bool,
    /// the reference has just run an instruction that goes on to the next one: the PC is not the target of
    /// anything, so it is neither looked up among the entries nor counted
    straight: bool,
    /// ... and it is the target of a branch out of a function, not of a call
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

impl FnVcpu {
    fn epoch(&self) -> u32 {
        unsafe { *self.rt.ctx32(ctx::EPOCH) }
    }
    fn cell64(&self, at: u64) -> *mut u64 {
        self.rt.base.wrapping_add(at as usize) as *mut u64
    }
    fn cell(&self, at: u64) -> *mut u32 {
        self.rt.base.wrapping_add(at as usize) as *mut u32
    }
    fn fetch_access(st: &ArchState) -> Access {
        Access {
            write: false,
            fetch: true,
            el0: st.pstate.el == 0,
        }
    }

    /// Every remembered translation is forgotten, and every unit is verified again before it next runs.
    fn forget_translations(&mut self) {
        unsafe { *self.rt.ctx32(ctx::EPOCH) += 1 };
        self.rt.flush_translations();
    }

    /// Another vCPU ran a TLBI since this one last looked: its translations go.
    fn tlbi_catch_up(&mut self) {
        let g = self.tlbi.count.load(Ordering::Acquire);
        if g != self.tlbi_seen {
            self.tlbi_seen = g;
            self.forget_translations();
        }
    }

    /// This vCPU ran a TLBI: every other vCPU forgets its translations before this one goes on (those outside
    /// translated code catch up before their next instruction).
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

    /// The key of the code at `va` under the current translation, if it can be fetched (from the reference's
    /// remembered translations).
    fn key_at(&mut self, va: u64) -> Option<Key> {
        let rt = &mut *self.rt;
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, va).ok()?;
        Some(Key {
            pa,
            cpl: rt.st.pstate.el,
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
        let cell = self.rt.ctx + rt::CELLS_OFF + slot as u64 * rt::CELL_BYTES;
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
    fn to_ctx(&mut self) {
        let rt = &*self.rt;
        let st = &rt.st;
        unsafe {
            for (r, x) in st.x.iter().enumerate() {
                *rt.ctx64(ctx::X + 8 * r as u64) = *x;
            }
            *rt.ctx64(ctx::SP) = st.sp();
            *rt.ctx64(ctx::PC) = st.pc;
            *rt.ctx32(ctx::FK) = rt::fk::NZCV;
            *rt.ctx64(ctx::FR) = st.pstate.nzcv as u64;
            *rt.ctx64(ctx::SP_EL0) = st.sp_el0;
            *rt.ctx64(ctx::TPIDR_EL0) = st.sys.tpidr_el0;
            *rt.ctx64(ctx::TPIDRRO_EL0) = st.sys.tpidrro_el0;
            *rt.ctx64(ctx::TPIDR_EL1) = st.sys.tpidr_el1;
            *rt.ctx64(ctx::DAIF) = st.pstate.daif as u64;
            for off in [
                ctx::EXC,
                ctx::STEP,
                ctx::DEPTH,
                ctx::CALLT,
                ctx::JSLOT,
                ctx::WHY,
            ] {
                *rt.ctx32(off) = 0;
            }
        }
    }

    /// The architectural state from the context block, after translated code left.
    fn from_ctx(&mut self) {
        let rt = &mut *self.rt;
        unsafe {
            for r in 0..31 {
                rt.st.x[r] = *rt.ctx64(ctx::X + 8 * r as u64);
            }
            let sp = *rt.ctx64(ctx::SP);
            rt.st.set_sp(sp);
            let pc = *rt.ctx64(ctx::PC);
            // (a computed target is taken as the PC takes it: with top-byte-ignore, the tag goes)
            rt.st.pc = crate::step::branch_addr(&rt.st, pc);
            rt.st.pstate.nzcv = rt::materialize(
                *rt.ctx32(ctx::FK),
                *rt.ctx64(ctx::FA),
                *rt.ctx64(ctx::FB),
                *rt.ctx64(ctx::FR),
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
        let st = &self.rt.st;
        let a = Self::fetch_access(st);
        pages.iter().all(|&(va, pa, _, _)| {
            translate(st, &self.rt.mem, va.wrapping_add(delta), a).is_ok_and(|t| t.pa == pa)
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
        let st = self.rt.st.clone();
        let mem = self.rt.mem.clone();
        let fetch = Self::fetch_access(&st);
        let mut pages: Vec<(u64, u64, u16, u16)> = Vec::new();
        let (world, me) = (self.world.clone(), self.me);
        let mut decode = |va: u64| -> Option<u32> {
            if va & 3 != 0 {
                return None;
            }
            let page = va & !0xfff;
            let off = (va & 0xfff) as u16;
            let pa_page = match pages.iter_mut().find(|p| p.0 == page) {
                Some(p) => {
                    p.2 = p.2.min(off);
                    p.3 = p.3.max(off + 4);
                    p.1
                }
                None => {
                    let t = translate(&st, &mem, page.wrapping_add(delta), fetch).ok()?;
                    let pa_page = t.pa & !0xfff;
                    // code must be in RAM
                    mem.locate(pa_page, 4096)?;
                    // (before the bytes are read: from now on a write to the page is heard of)
                    world.protect(me, pa_page);
                    pages.push((page, pa_page, off, off + 4));
                    pa_page
                }
            };
            mem.read_u32(pa_page | (va & 0xfff)).ok()
        };
        // a direct branch to a known function, to before this function's entry or far beyond it, is a tail call
        let known = &self.known_fn;
        let leaves = |t: u64| {
            t != orig
                && (known.contains(&(key.cpl, t.wrapping_add(delta)))
                    || t < orig
                    || t - orig > 0x1_0000)
        };
        let el0 = key.cpl == 0;
        let mut found = unit::discover(orig, &more, &mut decode, &leaves, el0);
        if let Some(a) = inside {
            let has = found.as_ref().is_some_and(|u| (u.lo..u.hi).contains(&a));
            if !has {
                return false;
            }
            if !more.contains(&a) {
                more.push(a);
                found = unit::discover(orig, &more, &mut decode, &leaves, el0);
            }
        }
        drop(decode);
        self.kill(slot);
        self.units[slot as usize].as_mut().unwrap().jump_targets = more;
        let Some(mut unit) = found else {
            return false;
        };
        let shared_memory = self.world.space.shared_memory();
        let el = key.cpl;
        // direct callees and branch targets outside the function: their slots (one whose entry cannot be fetched
        // now is reached through the dispatcher)
        let mut callees: Vec<u64> = Vec::new();
        let mut calls: std::collections::HashSet<u64> = Default::default();
        for b in &unit.blocks {
            for (a, i) in b.at() {
                match super::probe::probe(i, a, el0).kind {
                    super::probe::Kind::Call(t) => {
                        calls.insert(t);
                        callees.push(t);
                    }
                    super::probe::Kind::Branch(t) | super::probe::Kind::CondBranch(t)
                        if !unit.index.contains_key(&t) =>
                    {
                        callees.push(t)
                    }
                    _ => {}
                }
            }
        }
        callees.sort_unstable();
        callees.dedup();
        let mut callee_slots: HashMap<u64, (u32, u64)> = HashMap::new();
        for t in callees {
            let now = t.wrapping_add(delta);
            if let Ok(tr) = translate(&self.rt.st, &self.rt.mem, now, fetch) {
                let s = self.slot_of(Key { pa: tr.pa, cpl: el }, now);
                callee_slots.insert(t, (s, self.units[s as usize].as_ref().unwrap().orig));
                if calls.contains(&t) {
                    self.known_fn.insert((el, now));
                }
            }
        }
        let mut slot_for = |t: u64| callee_slots.get(&t).copied();
        let tbase = self.host.table_base();
        let made = now_ns();
        emit::settle_entries(&mut unit, el0);
        let table = unit
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&unit.entries, unit.lo));
        let wasm = emit::emit(
            &mut unit,
            el == 0,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            shared_memory,
            &mut slot_for,
        );
        // (natively, TM_DUMP_WASM=<directory>: each module built is written there, for inspection)
        #[cfg(not(target_arch = "wasm32"))]
        {
            static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> =
                std::sync::OnceLock::new();
            if let Some(dir) = DIR.get_or_init(|| std::env::var_os("TM_DUMP_WASM").map(Into::into))
            {
                let _ = std::fs::write(dir.join(format!("{slot}-{orig:x}.wasm")), &wasm);
            }
        }
        self.stats.translations += 1;
        self.stats.insns += unit.insns as u64;
        self.stats.wasm += wasm.len() as u64;
        self.stats.translate_ns += now_ns() - made;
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
        let el = key.cpl;
        let page_of = |va: u64| {
            r.pages
                .iter()
                .find(|p| p.0 == va & !0xfff)
                .map(|p| p.1 | (va & 0xfff))
        };
        let mut entry_keys = Vec::with_capacity(r.entries.len());
        for (k, &e) in r.entries.iter().enumerate() {
            if let Some(pa) = page_of(e) {
                self.entry_of.insert(Key { pa, cpl: el }, (slot, k as u32));
                entry_keys.push(Key { pa, cpl: el });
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
    fn apply_effects(&mut self) {
        let effects = std::mem::take(&mut self.effects);
        let mut broadcast = false;
        for e in &effects {
            match e {
                SysEffect::TlbFlushAll
                | SysEffect::TlbFlushAsid(_)
                | SysEffect::TlbFlushPage(_) => {
                    self.forget_translations();
                    broadcast = true;
                }
                SysEffect::TranslationChanged => self.forget_translations(),
                SysEffect::InterruptWindow => self.look = true,
                SysEffect::ModeChanged | SysEffect::CodeChanged => {}
            }
        }
        if broadcast {
            self.broadcast_tlbi();
        }
        self.effects = effects;
        self.effects.clear();
    }

    fn attention(&self) -> &AtomicU32 {
        // SAFETY: the word is in the context block, in the linear memory
        unsafe { &*(self.rt.ctx32(ctx::ATTN) as *const AtomicU32) }
    }

    /// Run translated code from `rip` if it is an entry of a unit that can run now (or becomes one). Returns
    /// whether translated code ran.
    fn try_translated(&mut self, machine: &mut (dyn Platform + '_)) -> bool {
        let pc = self.rt.st.pc;
        let at_call = std::mem::take(&mut self.at_call);
        let by_jump = std::mem::take(&mut self.by_jump);
        let Some(key) = self.key_at(pc) else {
            return false;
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
            return false;
        };
        let el = self.rt.st.pstate.el;
        {
            let cell = self.units[slot as usize].as_ref().unwrap().cell;
            let generation = unsafe { *self.cell(cell + 4) };
            self.recent[(pc >> 2) as usize & (RECENT - 1)] =
                (pc, el, slot, idx, cell, generation, delta);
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
        // ... and the TLBIs it has taken note of
        loop {
            let g = self.tlbi.count.load(Ordering::SeqCst);
            if g != self.tlbi_seen {
                self.tlbi_seen = g;
                self.forget_translations();
            }
            self.inside.store(g, Ordering::SeqCst);
            if self.tlbi.count.load(Ordering::SeqCst) == g {
                break;
            }
        }
        // (a TLBI caught up just now: the unit is verified again)
        if !self.verified(slot, delta) && !self.verify(slot, delta) {
            self.inside.store(u64::MAX, Ordering::SeqCst);
            self.seen.store(u64::MAX, Ordering::SeqCst);
            return false;
        }
        self.to_ctx();
        self.rt.machine =
            unsafe { std::mem::transmute::<&mut dyn Platform, *mut dyn Platform>(machine) };
        rt::CURRENT.with(|c| c.set(&mut *self.rt));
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
                rt::why::RETURNED
            };
            self.stats.exits[(reason as usize).min(rt::why::COUNT - 1)] += 1;
            // The short path: the guest function returned (or went to another known entry), nothing asks for
            // attention, and where it continues is an entry found recently that is still verified.
            let simple = matches!(
                reason,
                rt::why::RETURNED
                    | rt::why::INDIRECT_JUMP
                    | rt::why::CALLEE_LEFT
                    | rt::why::NO_UNIT
            );
            if !simple
                || unsafe {
                    *self.rt.ctx32(ctx::ATTN) | *self.rt.ctx32(ctx::EXC) | *self.rt.ctx32(ctx::STEP)
                } != 0
            {
                break;
            }
            let next = unsafe { *self.rt.ctx64(ctx::PC) };
            let r = self.recent[(next >> 2) as usize & (RECENT - 1)];
            if r.0 != next
                || r.1 != el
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
        rt::CURRENT.with(|c| c.set(std::ptr::null_mut()));
        self.inside.store(u64::MAX, Ordering::SeqCst);
        self.seen.store(u64::MAX, Ordering::SeqCst);
        self.rt.machine = std::ptr::null_mut::<NoMachine>() as *mut dyn Platform;
        self.from_ctx();
        self.no_heat = false;
        if unsafe { *self.rt.ctx32(ctx::WHY) } == rt::why::INDIRECT_JUMP {
            let jslot = unsafe { *self.rt.ctx32(ctx::JSLOT) };
            let d = unsafe { *self.rt.ctx64(ctx::DELTA) };
            let target = self.rt.st.pc.wrapping_sub(d);
            if jslot != 0 && self.learn(jslot - 1, target, 1, d) {
                self.no_heat = true;
            }
        }
        if let Some(e) = self.rt.pending.take() {
            let pc = self.rt.st.pc;
            exc::take(&mut self.rt.st, ExcKind::Sync, pc, Some(e));
            self.at_call = true;
            return true;
        }
        let callt = unsafe { *self.rt.ctx32(ctx::CALLT) };
        self.at_call = callt != 0;
        self.by_jump = callt == 2;
        // (the unit stopped in front of an instruction it does not translate: the reference runs it next)
        self.straight = unsafe { *self.rt.ctx32(ctx::STEP) } != 0;
        if self.straight
            && let Some(left) = self.stats.left.as_mut()
            && let Some(i) = self
                .rt
                .ref_tlb
                .fetch_pa(&self.rt.st, &self.rt.core.mem, self.rt.st.pc)
                .ok()
                .and_then(|pa| self.rt.mem.read_u32(pa).ok())
        {
            // (Rt, Rn cleared: the operation, not its registers)
            *left.entry(i & !0x3ff).or_default() += 1;
        }
        true
    }
}

/// A clock for the counts' times: none in the browser build (`std::time` is not there), which counts no time.
fn now_ns() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_nanos() as u64
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Whether `i` is BL or BLR (the next address is where the callee returns: an entry of the function).
fn is_call(i: u32) -> bool {
    i & 0xfc00_0000 == 0x9400_0000 || i & 0xffff_fc1f == 0xd63f_0000
}

/// Whether `i` may go anywhere but to the next instruction (branches, exception generation, system instructions).
fn may_branch(i: u32) -> bool {
    (i >> 26) & 0b111 == 0b101
}

impl Vcpu for FnVcpu {
    type Isa = Arm64;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut (dyn Platform + '_)) -> Exit {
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
            self.tlbi_catch_up();
            // the guest-physical map changed (a frame buffer moved with its BAR): the translations' host places go
            let map = self.rt.mem.generation();
            if map != self.map_seen {
                self.map_seen = map;
                self.forget_translations();
            }
            self.drop_written();
            match self.rt.st.activity {
                Activity::Off => return Exit::Halted,
                Activity::WaitForInterrupt => self.look = true,
                Activity::Running => {}
            }
            if std::mem::take(&mut self.look) {
                let (r, _) = self
                    .rt
                    .with_memory(&mut *machine, |m, st| sys::interrupts(st, m));
                match r {
                    Interrupts::Wait => {
                        self.look = true;
                        return Exit::Halted;
                    }
                    Interrupts::Taken => {
                        self.at_call = true;
                        self.straight = false;
                        continue;
                    }
                    Interrupts::Run => {}
                }
            }

            // translated code, if the PC is an entry of a unit that can run now (not while SCTLR_EL1.A asks
            // every access to be aligned: translated code does not check; at EL1 only with SP_EL1 in use, as
            // Linux runs, where reading SP_EL0 is allowed)
            let straight = std::mem::take(&mut self.straight);
            let st = &self.rt.st;
            let translatable = st.sys.sctlr_el1 & 2 == 0 && (st.pstate.el == 0 || st.pstate.spsel);
            // (a unit that stopped in front of an instruction it leaves to the reference: that runs next)
            if !straight && translatable && self.try_translated(&mut *machine) && !self.straight {
                continue;
            }

            // the reference: the instruction at the PC, and the next while they go straight on
            let tlbi = &self.tlbi;
            let mut tlbi_seen = self.tlbi_seen;
            let mut flushed = false;
            let mut effects = std::mem::take(&mut self.effects);
            let attention = self.attention() as *const AtomicU32;
            let (outcome, _) = self.rt.with_memory(&mut *machine, |m, st| {
                let mut n = 0u32;
                loop {
                    // another processor's TLBI: before this instruction, the translations are forgotten
                    let g = tlbi.count.load(Ordering::Acquire);
                    if g != tlbi_seen {
                        tlbi_seen = g;
                        m.tlb.flush();
                        flushed = true;
                    }
                    let word = m.fetch(st, st.pc).ok();
                    let r = step_checking(st, m, &mut effects, n > 0 && n.is_multiple_of(64));
                    n += 1;
                    let call = word.is_some_and(is_call);
                    let straight = word.is_some_and(|i| !may_branch(i));
                    let stop = !matches!(r, Step::Done)
                        || !straight
                        || !effects.is_empty()
                        || n >= BURST
                        // SAFETY: the word is in the linear memory
                        || unsafe { &*attention }.load(Ordering::Relaxed) != 0;
                    if stop {
                        break (r, call, straight && effects.is_empty(), n);
                    }
                }
            });
            self.effects = effects;
            self.tlbi_seen = tlbi_seen;
            if flushed {
                self.forget_translations();
            }
            let (r, call, straight, n) = outcome;
            self.steps += n as u64;
            self.stats.steps += n as u64;
            self.stats.bursts += 1;
            self.at_call = call;
            self.straight = straight;
            self.apply_effects();
            match r {
                Step::Done => {}
                Step::Waiting | Step::Off => return Exit::Halted,
                Step::Unsupported(what) => {
                    return Exit::Unsupported {
                        rip: self.rt.st.pc,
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
        // whatever was assumed about the translation is void
        self.forget_translations();
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Stop(self.rt.ctx32(ctx::ATTN) as *const AtomicU32))
    }
}
