//! The interpreting engine for arm64: the shared one ([`tm_engine::interp`]) with the reference meaning
//! (`crate::step`) on the reference's remembered translations ([`super::tlb`]). A TLBI is broadcast (the
//! architecture's inner-shareable ones reach every processor; the others are taken as such).

use tm_engine::dispatch::Said;
use tm_engine::interp::Interpret;
use tm_engine_api::{Exit, PhysMem};

use super::tlb;
use crate::arch::{Activity, ArchState};
use crate::step::{Step, step_checking};
use crate::{Arm64, Platform};

/// The interpreting engine for arm64.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// arm64, as the interpreting engine sees it.
pub struct Interpreting;

impl Interpret for Interpreting {
    type Isa = Arm64;
    type Tlb = tlb::Tlb;
    const NAME: &'static str = "arm64-interp";
    const BROADCAST_TLBI: bool = true;

    fn at(st: &ArchState) -> u64 {
        st.pc
    }
    fn forget(tlb: &mut tlb::Tlb) {
        tlb.flush();
    }
    fn step(
        st: &mut ArchState,
        tlb: &mut tlb::Tlb,
        mem: &PhysMem,
        machine: &mut (dyn Platform + '_),
        look: bool,
        said: &mut Vec<Said>,
    ) -> Result<(), Exit> {
        if st.activity == Activity::Off {
            return Err(Exit::Halted);
        }
        let mut wm = tlb::TlbMem {
            mem,
            platform: machine,
            tlb,
            written: None,
        };
        let mut fx = Vec::new();
        let r = step_checking(st, &mut wm, &mut fx, look);
        super::translating::said(&fx, said);
        match r {
            Step::Done => Ok(()),
            Step::Waiting | Step::Off => Err(Exit::Halted),
            Step::Unsupported(what) => Err(Exit::Unsupported { rip: st.pc, what }),
        }
    }
}
