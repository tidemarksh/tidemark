//! The interpreting engine, for every instruction set: guest code by the reference meaning, one instruction at a
//! time. A [`Kick`] is honoured within a bounded number of instructions, the state crosses only between runs. For
//! checking the machine and the firmware without translated code, and where no wasm host is at hand. What one
//! instruction does is the instruction set's ([`Interpret::step`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tm_engine_api::{Engine, Exit, Isa, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId};

use crate::layout::{ATTN_CHECK, ATTN_STOP};

/// What the instruction set's system semantics said, for the interpreter's loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// the address translation may have changed (one page, or all): what is remembered of it goes; `broadcast`: an
    /// invalidation every processor must have seen
    Flush { page: Option<u64>, broadcast: bool },
    /// the interrupts are to be looked at before the next instruction
    Look,
}

/// How many instructions run between two looks at the attention word.
const SLICE: u32 = 1024;

/// How many processors' places are kept for diagnosis.
pub const PLACES: usize = 64;

pub type State<I> = <<I as Interpret>::Isa as Isa>::State;
pub type Machine<'m, I> = <<I as Interpret>::Isa as Isa>::Machine<'m>;

/// An instruction set, as the interpreting engine sees it.
pub trait Interpret: 'static {
    type Isa: Isa;
    /// what a vCPU keeps for the instruction set: the translations it remembers (if its reference does), the list
    /// the system semantics say things in (kept, not made again for every instruction)
    type Own: Default + Send;
    const NAME: &'static str;
    /// TLB invalidations reach every processor (AArch64's TLBI)
    const BROADCAST_TLBI: bool;
    /// where the processor is, as an address (for diagnosis)
    fn at(st: &State<Self>) -> u64;
    /// Forget the remembered translations.
    fn forget(own: &mut Self::Own);
    /// Run instructions while the slice lets it ([`Slice::next`]), each with an interrupt first if one is to be
    /// looked for and can be taken; after each, [`Slice::done`] with what the system semantics said. An exit ends
    /// the run. (The loop is the instruction set's, so that what it builds for its memory accesses lasts the slice.)
    fn run(
        st: &mut State<Self>,
        own: &mut Self::Own,
        mem: &PhysMem,
        machine: &mut Machine<'_, Self>,
        slice: &mut Slice<'_>,
    ) -> Result<(), Exit>;
}

/// The engine's part of a slice of instructions: how many are left, when to look for interrupts, the broadcast
/// invalidations to catch up with.
pub struct Slice<'a> {
    left: u32,
    look: bool,
    steps: &'a mut u64,
    tlbi: Option<(&'a AtomicU64, &'a mut u64)>,
    said: &'a mut Vec<Said>,
}

/// The go-ahead for one instruction.
pub struct Go {
    /// look for an interrupt first
    pub look: bool,
    /// forget the remembered translations first (another processor's invalidation)
    pub forget: bool,
}

impl Slice<'_> {
    /// The next instruction may run (None: the slice is over).
    #[inline]
    pub fn next(&mut self) -> Option<Go> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let mut forget = false;
        if let Some((count, seen)) = &mut self.tlbi {
            let g = count.load(Ordering::Acquire);
            if g != **seen {
                **seen = g;
                forget = true;
            }
        }
        // the interrupts: at the start of a slice (a kick asks for it), every 64 instructions, and after the system
        // semantics say they may be taken now
        let look = self.look || self.steps.is_multiple_of(64);
        self.look = false;
        Some(Go { look, forget })
    }

    /// Where the instruction set puts what the system semantics said.
    #[inline]
    pub fn said(&mut self) -> &mut Vec<Said> {
        self.said
    }

    /// The instruction ran (and what the system semantics said is in [`Slice::said`]); true: forget the remembered
    /// translations now.
    #[inline]
    pub fn done(&mut self) -> bool {
        *self.steps += 1;
        if self.said.is_empty() {
            return false;
        }
        let mut forget = false;
        for s in self.said.drain(..) {
            match s {
                Said::Flush { broadcast, .. } => {
                    forget = true;
                    if broadcast && let Some((count, seen)) = &mut self.tlbi {
                        **seen = count.fetch_add(1, Ordering::AcqRel) + 1;
                    }
                }
                Said::Look => self.look = true,
            }
        }
        forget
    }
}

/// The engine.
pub struct InterpEngine<I: Interpret> {
    /// counts the broadcast TLB invalidations of every vCPU: each vCPU forgets its translations when this moves
    tlbi: Arc<AtomicU64>,
    /// where each processor is, every so many instructions (for diagnosis)
    pub at: Arc<[AtomicU64; PLACES]>,
    _isa: std::marker::PhantomData<fn() -> I>,
}

impl<I: Interpret> Default for InterpEngine<I> {
    fn default() -> Self {
        InterpEngine {
            tlbi: Default::default(),
            at: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
            _isa: std::marker::PhantomData,
        }
    }
}

/// A vCPU's attention word.
struct Attention(Arc<AtomicU32>);

impl Kick for Attention {
    fn kick(&self, reason: KickReason) {
        let bit = match reason {
            KickReason::Stop => ATTN_STOP,
            KickReason::Interrupt => ATTN_CHECK,
        };
        self.0.fetch_or(bit, Ordering::SeqCst);
    }
    fn stop_word(&self) -> *const AtomicU32 {
        Arc::as_ptr(&self.0)
    }
}

pub struct InterpVcpu<I: Interpret> {
    id: VcpuId,
    st: State<I>,
    mem: PhysMem,
    attention: Arc<AtomicU32>,
    own: I::Own,
    /// the engine's count of broadcast invalidations, and the value this vCPU's translations were last made under
    tlbi: Arc<AtomicU64>,
    tlbi_seen: u64,
    /// the generation of the guest-physical map the translations were made under
    map_generation: u64,
    /// the regions placed in it and taken away seen so far (`PhysMem::placements`)
    placements: u64,
    at: Arc<[AtomicU64; PLACES]>,
    said: Vec<Said>,
    /// the number of instructions run (for measurements)
    pub steps: u64,
}

impl<I: Interpret> Engine for InterpEngine<I> {
    type Isa = I::Isa;
    type Vcpu = InterpVcpu<I>;

    fn name(&self) -> &'static str {
        I::NAME
    }

    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem {
        PhysMem::alloc(bytes, regions, None)
    }

    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: State<I>) -> InterpVcpu<I> {
        InterpVcpu {
            id,
            st: state,
            mem,
            attention: Arc::new(AtomicU32::new(0)),
            own: I::Own::default(),
            tlbi: self.tlbi.clone(),
            tlbi_seen: self.tlbi.load(Ordering::SeqCst),
            map_generation: 0,
            placements: 0,
            at: self.at.clone(),
            said: Vec::new(),
            steps: 0,
        }
    }
}

impl<I: Interpret> Vcpu for InterpVcpu<I> {
    type Isa = I::Isa;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut Machine<'_, I>) -> Exit {
        loop {
            if self.attention.swap(0, Ordering::SeqCst) & ATTN_STOP != 0 {
                return Exit::Stopped;
            }
            // (the guest-physical map may have changed while the vCPU was out)
            let map = self.mem.generation();
            let placements = self.mem.placements();
            if map != self.map_generation || placements != self.placements {
                I::forget(&mut self.own);
                self.map_generation = map;
                self.placements = placements;
            }
            let before = self.steps;
            let mut slice = Slice {
                left: SLICE,
                look: true,
                steps: &mut self.steps,
                tlbi: I::BROADCAST_TLBI.then_some((&*self.tlbi, &mut self.tlbi_seen)),
                said: &mut self.said,
            };
            let r = I::run(&mut self.st, &mut self.own, &self.mem, machine, &mut slice);
            if self.steps >> 16 != before >> 16
                && let Some(a) = self.at.get(self.id.0 as usize)
            {
                a.store(I::at(&self.st), Ordering::Relaxed);
            }
            if let Err(e) = r {
                return e;
            }
        }
    }

    fn state(&mut self) -> State<I> {
        self.st.clone()
    }

    fn set_state(&mut self, state: &State<I>) {
        self.st = state.clone();
        I::forget(&mut self.own);
    }

    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Attention(self.attention.clone()))
    }
}
