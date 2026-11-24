//! The interpreting engine, for every instruction set: guest code by the reference meaning, one instruction at a
//! time. A [`Kick`] is honoured within a bounded number of instructions, the state crosses only between runs. For
//! checking the machine and the firmware without translated code, and where no wasm host is at hand. What one
//! instruction does is the instruction set's ([`Interpret::step`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tm_engine_api::{Engine, Exit, Isa, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId};

use crate::dispatch::Said;
use crate::layout::{ATTN_CHECK, ATTN_STOP};

/// How many instructions run between two looks at the attention word.
const SLICE: u32 = 1024;

/// How many processors' places are kept for diagnosis.
pub const PLACES: usize = 64;

pub type State<I> = <<I as Interpret>::Isa as Isa>::State;
pub type Machine<'m, I> = <<I as Interpret>::Isa as Isa>::Machine<'m>;

/// An instruction set, as the interpreting engine sees it.
pub trait Interpret: 'static {
    type Isa: Isa;
    /// what a vCPU remembers of address translations (nothing, if the reference walks them every time)
    type Tlb: Default + Send;
    const NAME: &'static str;
    /// TLB invalidations reach every processor (arm64's TLBI)
    const BROADCAST_TLBI: bool;
    /// where the processor is, as an address (for diagnosis)
    fn at(st: &State<Self>) -> u64;
    fn forget(tlb: &mut Self::Tlb);
    /// One instruction (first an interrupt, if `look` and one can be taken); what the system semantics said goes to
    /// `said`. An exit ends the run.
    fn step(
        st: &mut State<Self>,
        tlb: &mut Self::Tlb,
        mem: &PhysMem,
        machine: &mut Machine<'_, Self>,
        look: bool,
        said: &mut Vec<Said>,
    ) -> Result<(), Exit>;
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
    tlb: I::Tlb,
    /// the engine's count of broadcast invalidations, and the value this vCPU's translations were last made under
    tlbi: Arc<AtomicU64>,
    tlbi_seen: u64,
    /// the generation of the guest-physical map the translations were made under
    map_generation: u64,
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
            tlb: I::Tlb::default(),
            tlbi: self.tlbi.clone(),
            tlbi_seen: self.tlbi.load(Ordering::SeqCst),
            map_generation: 0,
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
            if map != self.map_generation {
                I::forget(&mut self.tlb);
                self.map_generation = map;
            }
            // the interrupts: at the start of a slice (a kick asks for it), every 64 instructions, and after the
            // system semantics say they may be taken now
            let mut look = true;
            for _ in 0..SLICE {
                // another processor's invalidation: before this instruction, the translations are forgotten
                if I::BROADCAST_TLBI {
                    let g = self.tlbi.load(Ordering::Acquire);
                    if g != self.tlbi_seen {
                        self.tlbi_seen = g;
                        I::forget(&mut self.tlb);
                    }
                }
                let now = look || self.steps.is_multiple_of(64);
                look = false;
                if let Err(e) = I::step(
                    &mut self.st,
                    &mut self.tlb,
                    &self.mem,
                    machine,
                    now,
                    &mut self.said,
                ) {
                    return e;
                }
                self.steps += 1;
                if self.steps.is_multiple_of(65536)
                    && let Some(a) = self.at.get(self.id.0 as usize)
                {
                    a.store(I::at(&self.st), Ordering::Relaxed);
                }
                if self.said.is_empty() {
                    continue;
                }
                for s in self.said.drain(..) {
                    match s {
                        Said::Flush { broadcast, .. } => {
                            I::forget(&mut self.tlb);
                            if broadcast && I::BROADCAST_TLBI {
                                self.tlbi_seen = self.tlbi.fetch_add(1, Ordering::AcqRel) + 1;
                            }
                        }
                        Said::Look => look = true,
                    }
                }
            }
        }
    }

    fn state(&mut self) -> State<I> {
        self.st.clone()
    }

    fn set_state(&mut self, state: &State<I>) {
        self.st = state.clone();
        I::forget(&mut self.tlb);
    }

    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Attention(self.attention.clone()))
    }
}
