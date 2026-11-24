//! The interpreting engine for x86-64: the shared one ([`tm_engine::interp`]) with the reference meaning
//! (`crate::step`), which walks the page tables on every access.

use tm_engine::dispatch::Said;
use tm_engine::interp::Interpret;
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState, rflags, seg};
use crate::step::{Step, deliver_interrupt, step};
use crate::{Platform as Machine, WalkMem, X86_64};

/// The interpreting engine for x86-64.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// x86-64, as the interpreting engine sees it.
pub struct Interpreting;

fn exit_of(r: Step, st: &ArchState) -> Result<(), Exit> {
    match r {
        Step::Done | Step::Halted => Ok(()),
        Step::Shutdown => Err(Exit::Shutdown),
        Step::Unsupported(what) => Err(Exit::Unsupported { rip: st.rip, what }),
    }
}

impl Interpret for Interpreting {
    type Isa = X86_64;
    type Tlb = ();
    const NAME: &'static str = "interp";
    const BROADCAST_TLBI: bool = false;

    /// the linear address of the instruction
    fn at(st: &ArchState) -> u64 {
        st.seg[seg::CS].base.wrapping_add(st.rip)
    }
    fn forget(_: &mut ()) {}
    fn step(
        st: &mut ArchState,
        _: &mut (),
        mem: &PhysMem,
        machine: &mut (dyn Machine + '_),
        look: bool,
        _said: &mut Vec<Said>,
    ) -> Result<(), Exit> {
        if st.activity == Activity::Shutdown {
            return Err(Exit::Shutdown);
        }
        // (a halted processor looks for an interrupt every time; the processor's own timer and the 8259s raise
        // them without a kick)
        let mut fx = Vec::new();
        if (look || st.activity == Activity::Halted)
            && st.rflags & rflags::IF != 0
            && !st.interrupt_shadow
            && let Some(v) = machine.pending_interrupt()
        {
            machine.acknowledge_interrupt(v);
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            exit_of(deliver_interrupt(st, &mut wm, v, &mut fx), st)?;
        }
        if st.activity == Activity::Halted || st.activity == Activity::WaitForSipi {
            return Err(Exit::Halted);
        }
        let mut wm = WalkMem {
            mem,
            platform: machine,
        };
        // (what the system semantics say needs nothing here: nothing is remembered, and the interrupts are looked
        // at often)
        exit_of(step(st, &mut wm, &mut fx), st)
    }
}
