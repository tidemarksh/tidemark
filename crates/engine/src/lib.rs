//! An engine whose unit of translation is the activation of a guest function.
//!
//! One guest function (the code reachable from the target of a CALL, up to its returns) becomes one wasm function.
//! A guest CALL is a wasm call, a guest RET a wasm return. The general registers and the flags of the last
//! operation are wasm locals for the whole activation; they are written to the context block only at calls and
//! when the unit leaves. Whatever the unit does not translate (privileged instructions, floating point for now)
//! is run by the reference meaning (`tm_isa_x86_64::step`), as is code that has not run often enough to be
//! translated.

pub mod emit;
pub mod host;
pub mod rt;
pub mod unit;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use host::{CodeHost, EXITED};
use iced_x86::Instruction;
use rt::{ATTN_CHECK, ATTN_STOP, Runtime, ctx};
use tm_engine_api::{Engine, Exit, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId, WriteObserver};
use tm_isa_x86_64::arch::{Activity, rflags, seg};
use tm_isa_x86_64::effect::{Access, SysEffect};
use tm_isa_x86_64::flags::materialize;
use tm_isa_x86_64::paging::{self, PagingMode};
use tm_isa_x86_64::step::{Step, deliver_exception, deliver_interrupt, step};
use tm_isa_x86_64::sys::insn::is_sys_cached;
use tm_isa_x86_64::{ArchState, Platform as Machine, X86_64};
use tm_isa_x86_64::{LinearMem, WalkMem};

/// By default a unit is translated when its entry has been reached this many times.
pub const HOT: u32 = 64;

/// How many arrivals at places that are not yet entries of a translated function are waited for before it is
/// translated again for the first time.
const FIRST_RETRANSLATION: u32 = 1;

/// Size of the dispatcher's table of recently found entries.
const RECENT: usize = 1 << 14;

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

impl WriteObserver for Written {
    fn written(&self, addr: u64, len: u64) {
        self.0.lock().unwrap().push((addr, len));
        self.1.store(true, Ordering::SeqCst);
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
    seen: Arc<AtomicU64>,
}

/// What the vCPUs of one engine share.
pub struct World {
    space: Arc<dyn host::Space>,
    /// the next free offset of the arena
    next: Mutex<u64>,
    /// the store of built modules: the next free offset, and the freed places by their size
    store: Mutex<(u64, HashMap<u64, Vec<u64>>)>,
    /// bytes of the arena given to the vCPUs' blocks and to tables of entries
    arena_used: [AtomicU64; 2],
    /// per physical page: some vCPU has translated code from it
    code: Vec<AtomicU8>,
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
    /// by slot: how many recipes the unit has had. A vCPU whose translation is of an older recipe translates the
    /// unit again when it next comes to it, so that all vCPUs come to hold the same code.
    versions: Vec<AtomicU32>,
}

impl Drop for Recipe {
    fn drop(&mut self) {
        // (nobody can install it any more: its room in the store is free)
        if let Some(w) = self.world.upgrade() {
            w.store_free(self.wasm.0, self.wasm.1);
        }
    }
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
    wasm: (u64, u64),
    world: std::sync::Weak<World>,
    lo: u64,
    hi: u64,
    pages: Vec<(u64, u64, u16, u16)>,
    insns: u32,
    callees: Vec<u32>,
}

impl World {
    /// Zeroed bytes in the linear memory: their offset.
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
            (s.0 as u64) < rt::MAX_SLOTS,
            "more units than there are slots"
        );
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
    fn tell(&self, from: Option<usize>, addr: u64, len: u64) {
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
struct Outside(Arc<World>);

impl WriteObserver for Outside {
    fn written(&self, addr: u64, len: u64) {
        self.0.tell(None, addr, len);
    }
}

pub struct FnEngine {
    world: std::sync::OnceLock<Arc<World>>,
    /// makes the space once the size of the RAM is known
    make_space: Mutex<Option<Box<dyn FnOnce(u64) -> Arc<dyn host::Space> + Send>>>,
    hot: u32,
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
        }
    }
}

impl Engine for FnEngine {
    type Isa = X86_64;
    type Vcpu = FnVcpu;

    fn name(&self) -> &'static str {
        "fn"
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
        // this vCPU's block: context, tables, verification words (rt::BLOCK_BYTES)
        let ctx_at = world.alloc(rt::BLOCK_BYTES, 4096);
        world.arena_used[0].fetch_add(rt::BLOCK_BYTES, Ordering::SeqCst);
        host.set_base(ctx_at as u32);
        let (tlb_at, calls_at) = (ctx_at + rt::TLB_OFF, ctx_at + rt::CALLS_OFF);
        let base = world.space.base();
        let written: Arc<Written> = Arc::default();
        let seen = Arc::new(AtomicU64::new(u64::MAX));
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
            tlb: [tlb_at, tlb_at + rt::TLB_BYTES],
            calls: [calls_at, calls_at + rt::CALLS_BYTES],
            tbase: host.table_base(),
            tlb_mode: None,
            tlb_used: [Vec::new(), Vec::new()],
        });
        unsafe { *rt.ctx32(ctx::EPOCH) = 1 };
        let mut rt = rt;
        rt.tlb_init();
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
            rt,
            units: Vec::new(),
            by_key: HashMap::new(),
            known_fn: Default::default(),
            entry_of: HashMap::new(),
            heat: HashMap::new(),
            effects: Vec::new(),
            at_call: false,
            straight: false,
            written_spare: Vec::new(),
            by_jump: false,
            no_heat: false,
            recent: vec![(1, 0, 0, 0, 0, 0, 0); RECENT],
        }
    }
}

/// (only to give a null machine pointer a type)
struct NoMachine;
impl tm_isa_x86_64::Platform for NoMachine {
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

pub struct FnVcpu {
    id: VcpuId,
    hot: u32,
    /// compiles and calls this vCPU's translated code (it belongs to the vCPU's thread)
    host: Box<dyn CodeHost>,
    world: Arc<World>,
    me: usize,
    /// writes to guest RAM by others, until the dispatcher looks
    written: Arc<Written>,
    seen: Arc<AtomicU64>,
    /// the generation of code pages at which the remembered translations were last forgotten
    taken_note: u64,
    /// the generation of the guest-physical map the TLB was filled under (`PhysMem::generation`)
    map_seen: u64,
    rt: Box<Runtime>,
    /// by slot
    units: Vec<Option<UnitInfo>>,
    /// the unit of a function, by the key of its entry
    by_key: HashMap<Key, u32>,
    /// (privilege level, linear address) of what is known to be a function entry: the target of a call
    known_fn: std::collections::BTreeSet<(u8, u64)>,
    /// where translated code can be entered: (slot, entry index), by the key of the address
    entry_of: HashMap<Key, (u32, u32)>,
    heat: HashMap<Key, u32>,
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
}

/// Instructions a unit does not translate: the reference runs them, one at a time.
fn is_terminal(i: &Instruction) -> bool {
    is_sys_cached(i)
}

impl FnVcpu {
    /// The guest's memory, without counting one more holder of it. (The count is one word that every vCPU's thread
    /// would write on every turn of its dispatcher.)
    fn mem<'a>(&self) -> &'a PhysMem {
        // SAFETY: the runtime (boxed, never moved) holds the memory for as long as the vCPU exists, and nothing
        // replaces it; the reference is used within one turn of the dispatcher
        unsafe { &*(&self.rt.mem as *const PhysMem) }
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

    /// The key of the code at `va` under the current mapping, if it can be fetched.
    fn key_at(&self, va: u64) -> Option<Key> {
        let st = &self.rt.st;
        let cpl = st.cpl();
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
            insns: 0,
            wasm: 0,
            version: 0,
            table: (0, 0),
        });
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
            *rt.ctx32(ctx::EXC) = 0;
            *rt.ctx32(ctx::STEP) = 0;
            *rt.ctx32(ctx::DEPTH) = 0;
            *rt.ctx32(ctx::CALLT) = 0;
            *rt.ctx32(ctx::JSLOT) = 0;
            *rt.ctx32(ctx::WHY) = 0;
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
        let ok = u.pages.iter().all(|&(va, pa, _, _)| {
            paging::walk(
                &mode,
                &self.rt.mem,
                va.wrapping_add(delta),
                Access::Execute,
                user,
            )
            .is_ok_and(|l| l.page == pa)
        });
        if ok {
            unsafe {
                *self.cell(cell) = self.epoch();
                *self.cell64(cell + 8) = delta;
            }
        }
        ok
    }

    /// The unit is verified for the current mapping with this delta.
    fn verified(&self, slot: u32, delta: u64) -> bool {
        let cell = self.units[slot as usize].as_ref().unwrap().cell;
        unsafe { *self.cell(cell) == self.epoch() && *self.cell64(cell + 8) == delta }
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
        if let Some(r) = recipe
            .as_ref()
            .filter(|r| own.iter().chain(inside.iter()).all(|a| r.more.contains(a)))
        {
            // what another vCPU built is this vCPU's too, if the same code is mapped here
            let (mode, user) = (PagingMode::of(&self.rt.st), self.rt.st.cpl() == 3);
            if r.pages.iter().all(|&(va, pa, _, _)| {
                paging::walk(
                    &mode,
                    &self.rt.mem,
                    va.wrapping_add(delta),
                    Access::Execute,
                    user,
                )
                .is_ok_and(|l| l.page == pa)
            }) {
                self.kill(slot);
                self.units[slot as usize].as_mut().unwrap().jump_targets = r.more.clone();
                self.install(slot, r, delta);
                return true;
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
        let mut decode = |va: u64| -> Option<Instruction> {
            let mut wm = WalkMem {
                mem: &mem,
                platform: &mut *machine,
            };
            let mut buf = [0u8; 15];
            let n = wm.fetch(&st, va.wrapping_add(delta), &mut buf).ok()?;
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
                        let l = paging::walk(
                            &mode,
                            &mem,
                            page.wrapping_add(delta),
                            Access::Execute,
                            user,
                        )
                        .ok()?;
                        // code must be in RAM
                        mem.locate(l.page, 4096)?;
                        // (before the bytes are read: from now on a write to the page is heard of)
                        world.protect(me, l.page);
                        pages.push((page, l.page, first, last));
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
            mem3.read(l.page | (at & 0xfff), &mut b).ok()?;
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
        let mut found =
            unit::discover(orig, &more, &mut decode, &is_terminal, &leaves, &mut read32);
        if let Some(a) = inside {
            // an instruction found from the entry, or an address between the function's instructions that the
            // search did not reach (it is reached through a jump table) with no known function entry in between
            let has = found.as_ref().is_some_and(|u| (u.lo..u.hi).contains(&a));
            if !has {
                return false;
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
            return false;
        };
        let shared_memory = self.world.space.shared_memory();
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
                if calls.contains(&t) {
                    self.known_fn.insert((cpl, now));
                }
            }
        }
        let mut slot_for = |t: u64| callee_slots.get(&t).copied();
        let tbase = self.host.table_base();
        let world = self.world.clone();
        let mut op_index = |op: rt::Op| world.op_index(op);
        // the entries are final from here
        emit::settle_entries(&mut unit, &is_terminal);
        let table = unit
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&unit.entries, unit.lo));
        let out = emit::emit(
            &mut unit,
            &is_terminal,
            cpl == 3,
            slot,
            tbase,
            table.as_ref().map(|t| t.0),
            shared_memory,
            &mut slot_for,
            &mut op_index,
        );
        // the recipe, with what was built from it, for all vCPUs
        let recipe = {
            let mut recipes = self.world.recipes.lock().unwrap();
            let version = self.world.versions[slot as usize].fetch_add(1, Ordering::SeqCst) + 1;
            let mut callees: Vec<u32> = callee_slots.values().map(|c| c.0).collect();
            callees.sort_unstable();
            let at = self.world.store_alloc(out.wasm.len() as u64);
            self.world.space.store_put(at, &out.wasm);
            let recipe = Arc::new(Recipe {
                version,
                more: self.units[slot as usize]
                    .as_ref()
                    .unwrap()
                    .jump_targets
                    .clone(),
                entries: unit.entries.clone(),
                table,
                wasm: (at, out.wasm.len() as u64),
                world: Arc::downgrade(&self.world),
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
        if let Err(e) = self.host.install(slot, r.wasm.0, r.wasm.1) {
            panic!("the module of the unit at {:#x} was rejected: {e}", orig);
        }
        for &(_, pa, first, last) in &r.pages {
            // (the page is known to all as holding code since the unit was first built)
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
                entry_keys.push(Key { pa, cpl });
            }
        }
        self.rt.by_pa.insert((key.pa, key.cpl), (slot, orig));
        let epoch = self.epoch();
        let u = self.units[slot as usize].as_mut().unwrap();
        if u.hi != 0 {}
        u.pages = r.pages.clone();
        u.entry_keys = entry_keys;
        u.insns = r.insns;
        u.version = r.version;
        u.wasm = r.wasm.1 as u32;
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
        // each time, four times as many arrivals are waited for.)
        if u.fresh_targets > 0 && u.misses >= u.retranslate_at {
            u.retranslate_at = (u.retranslate_at * 4).min(1 << 20);
            u.fresh_targets = 0;
            self.translate(slot, machine, None, delta);
        }
        true
    }

    fn apply_effects(&mut self) {
        for e in std::mem::take(&mut self.effects) {
            if matches!(
                e,
                SysEffect::TlbFlushAll | SysEffect::TlbFlushNonGlobal | SysEffect::TlbFlushPage(_)
            ) {
                // the mapping may have changed: every unit is verified again before it next runs
                unsafe { *self.rt.ctx32(ctx::EPOCH) += 1 };
                match e {
                    // one page: the other remembered translations stay
                    SysEffect::TlbFlushPage(va) => self.rt.tlb_flush_page(va),
                    _ => {
                        self.rt.tlb_flush();
                    }
                }
            }
        }
    }

    fn attention(&self) -> &AtomicU32 {
        // SAFETY: the word is in the context block, in the linear memory
        unsafe { &*(self.rt.ctx32(ctx::ATTN) as *const AtomicU32) }
    }
}

impl Vcpu for FnVcpu {
    type Isa = X86_64;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut (dyn Machine + '_)) -> Exit {
        loop {
            // (an exchange is a locked instruction: mostly there is nothing to take)
            let attn = if self.attention().load(Ordering::SeqCst) != 0 {
                self.attention().swap(0, Ordering::SeqCst)
            } else {
                0
            };
            if attn & ATTN_STOP != 0 {
                return Exit::Stopped;
            }
            // the guest-physical map changed (a frame buffer moved with its BAR): the TLB's host pointers go
            let map = self.rt.mem.generation();
            if map != self.map_seen {
                self.map_seen = map;
                self.rt.tlb_flush();
            }
            self.drop_written();
            if self.rt.st.activity == Activity::Shutdown {
                return Exit::Shutdown;
            }
            if self.rt.st.rflags & rflags::IF != 0 && !self.rt.st.interrupt_shadow {
                if let Some(v) = machine.pending_interrupt() {
                    machine.acknowledge_interrupt(v);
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
                                rip: self.rt.st.rip,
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
                    if let Some((slot, _, delta)) = at_entry(self) {
                        let newest = self.world.versions[slot as usize].load(Ordering::SeqCst);
                        if self.units[slot as usize].as_ref().unwrap().version != newest {
                            self.translate(slot, machine, None, delta);
                            self.units[slot as usize].as_mut().unwrap().version = newest;
                        }
                    }
                    match at_entry(self) {
                        Some((slot, idx, delta)) => {
                            if self.verified(slot, delta) || self.verify(slot, delta) {
                                run = Some((slot, idx, delta));
                            }
                        }
                        // (inside a function whose jump there was just learned: not the start of anything)
                        None if self.no_heat && !at_call => {}
                        None => {
                            // a function is translated when it has been called often enough; code that the
                            // dispatcher keeps arriving at some other way, when that has happened much more often
                            if at_call && !by_jump {
                                self.known_fn.insert((key.cpl, rip));
                            }
                            let h = self.heat.entry(key).or_insert(0);
                            *h += if at_call { 8 } else { 1 };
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
                    let status = self.host.call(slot);
                    let reason = if status == EXITED {
                        unsafe { *self.rt.ctx32(ctx::WHY) }
                    } else {
                        rt::why::RETURNED
                    };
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
                    let r = self.recent[(next >> 1) as usize & (RECENT - 1)];
                    if r.0 != next
                        || r.1 != cpl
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
                                rip: self.rt.st.rip,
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

            let mem = self.mem();
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            // (a call makes the next address the entry of a function)
            // (only 64-bit code is translated: the hint is for it)
            let decoded = if self.rt.st.long_mode_code() {
                tm_isa_x86_64::step::decode(&self.rt.st, &mut wm).ok()
            } else {
                None
            };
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
            self.apply_effects();
            // (an exception delivered by the step, or a string instruction that is not finished, goes elsewhere)
            self.straight = matches!(r, Step::Done) && next_if_straight == Some(self.rt.st.rip);
            match r {
                Step::Done | Step::Halted => {}
                Step::Shutdown => return Exit::Shutdown,
                Step::Unsupported(what) => {
                    return Exit::Unsupported {
                        rip: self.rt.st.rip,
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
        // whatever was assumed about the mapping is void
        unsafe { *self.rt.ctx32(ctx::EPOCH) += 1 };
        self.rt.tlb_flush();
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Stop(self.rt.ctx32(ctx::ATTN) as *const AtomicU32))
    }
}
