//! The interpreting engine: guest code by the reference meaning, one instruction at a time (`crate::step`), with
//! the translations of the pages remembered ([`super::tlb`]). A [`Kick`] is honoured within a bounded number of
//! instructions, the state crosses only between runs. For checking the machine and the firmware without
//! translated code, and where no wasm host is at hand.

use super::tlb;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::arch::{Activity, ArchState};
use crate::step::{Step, SysEffect, step_checking};
use crate::{Arm64, Platform};
use tm_engine_api::{Engine, Exit, Kick, KickReason, PhysMem, Region, Vcpu, VcpuId};

/// How many instructions run between two looks at the attention word.
const SLICE: u32 = 1024;

const ATTN_STOP: u32 = 1;
const ATTN_CHECK: u32 = 2;

/// The engine.
#[derive(Default)]
pub struct InterpEngine {
    /// counts the TLB invalidations of every vCPU: a TLBI is broadcast (the architecture's inner-shareable ones reach
    /// every processor; the others are taken as such), each vCPU forgets its translations when this moves
    tlbi: Arc<AtomicU64>,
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

pub struct InterpVcpu {
    id: VcpuId,
    st: ArchState,
    mem: PhysMem,
    attention: Arc<AtomicU32>,
    tlb: tlb::Tlb,
    /// the engine's TLBI count, and the value this vCPU's TLB was last made under
    tlbi: Arc<AtomicU64>,
    tlbi_seen: u64,
    /// the generation of the guest-physical map the TLB was made under
    map_generation: u64,
    /// the number of instructions run (for measurements)
    pub steps: u64,
}

impl Engine for InterpEngine {
    type Isa = Arm64;
    type Vcpu = InterpVcpu;

    fn name(&self) -> &'static str {
        "arm64-interp"
    }

    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem {
        PhysMem::alloc(bytes, regions, None)
    }

    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: ArchState) -> InterpVcpu {
        InterpVcpu {
            id,
            st: state,
            mem,
            attention: Arc::new(AtomicU32::new(0)),
            tlb: tlb::Tlb::default(),
            tlbi: self.tlbi.clone(),
            tlbi_seen: self.tlbi.load(Ordering::SeqCst),
            map_generation: 0,
            steps: 0,
        }
    }
}

impl Vcpu for InterpVcpu {
    type Isa = Arm64;

    fn id(&self) -> VcpuId {
        self.id
    }

    fn run(&mut self, machine: &mut (dyn Platform + '_)) -> Exit {
        let mut fx = Vec::new();
        loop {
            if self.attention.swap(0, Ordering::SeqCst) & ATTN_STOP != 0 {
                return Exit::Stopped;
            }
            if self.st.activity == Activity::Off {
                return Exit::Halted;
            }
            // (the guest-physical map may have changed while the vCPU was out)
            let map = self.mem.generation();
            if map != self.map_generation {
                self.tlb.flush();
                self.map_generation = map;
            }
            let mut wm = tlb::TlbMem {
                mem: &self.mem,
                platform: &mut *machine,
                tlb: &mut self.tlb,
                written: None,
            };
            let mut check = true;
            for n in 0..SLICE {
                // another processor's TLBI: before this instruction, the translations are forgotten
                let tlbi = self.tlbi.load(Ordering::Acquire);
                if tlbi != self.tlbi_seen {
                    self.tlbi_seen = tlbi;
                    wm.tlb.flush();
                }
                // the interrupt lines: every 64 instructions, and after the masks or the interrupt registers changed
                let look = check || n % 64 == 0;
                check = false;
                match step_checking(&mut self.st, &mut wm, &mut fx, look) {
                    Step::Done => {}
                    Step::Waiting | Step::Off => return Exit::Halted,
                    Step::Unsupported(what) => {
                        return Exit::Unsupported {
                            rip: self.st.pc,
                            what,
                        };
                    }
                }
                self.steps += 1;
                if !fx.is_empty() {
                    // any change of translations: forget them all (a change of level needs nothing: the entries are
                    // kept apart by whether EL0's access is checked)
                    if fx.iter().any(|e| {
                        !matches!(
                            e,
                            SysEffect::InterruptWindow
                                | SysEffect::CodeChanged
                                | SysEffect::ModeChanged
                        )
                    }) {
                        wm.tlb.flush();
                    }
                    // a TLBI reaches the other processors too
                    if fx.iter().any(|e| {
                        matches!(
                            e,
                            SysEffect::TlbFlushAll
                                | SysEffect::TlbFlushAsid(_)
                                | SysEffect::TlbFlushPage(_)
                        )
                    }) {
                        self.tlbi_seen = self.tlbi.fetch_add(1, Ordering::AcqRel) + 1;
                    }
                    check = fx.contains(&SysEffect::InterruptWindow);
                    fx.clear();
                }
            }
        }
    }

    fn state(&mut self) -> ArchState {
        self.st.clone()
    }

    fn set_state(&mut self, state: &ArchState) {
        self.st = state.clone();
    }

    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Attention(self.attention.clone()))
    }
}
