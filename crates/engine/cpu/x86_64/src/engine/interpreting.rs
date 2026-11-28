//! The interpreting engine for x86-64: every instruction by the reference meaning (`crate::step`), on the shared
//! interpreting engine (`tm_engine::interp`). What translated code is compared with.

use tm_engine::interp::{Interpret, Slice};
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState, rflags, seg};
use crate::effect::SysEffect;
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
        Step::Unsupported(what) => Err(Exit::Unsupported { pc: st.rip, what }),
        Step::User(stop) => Err(crate::user::exit_of(stop)),
    }
}

impl Interpret for Interpreting {
    type Isa = X86_64;
    type Own = Vec<SysEffect>;
    const NAME: &'static str = "interp";
    const BROADCAST_TLBI: bool = false;

    /// the linear address of the instruction
    fn at(st: &ArchState) -> u64 {
        st.seg[seg::CS].base.wrapping_add(st.rip)
    }
    fn forget(_: &mut Vec<SysEffect>) {}
    fn run(
        st: &mut ArchState,
        fx: &mut Vec<SysEffect>,
        mem: &PhysMem,
        machine: &mut (dyn Machine + '_),
        slice: &mut Slice<'_>,
    ) -> Result<(), Exit> {
        while let Some(go) = slice.next() {
            if st.activity == Activity::Shutdown {
                return Err(Exit::Shutdown);
            }
            // (a halted processor looks for an interrupt every time; the processor's own timer and the 8259s raise
            // them without a kick)
            if (go.look || st.activity == Activity::Halted)
                && st.rflags & rflags::IF != 0
                && !st.interrupt_shadow
                && let Some(v) = machine.pending_interrupt()
            {
                machine.acknowledge_interrupt(v);
                let mut wm = WalkMem {
                    mem,
                    platform: machine,
                };
                let r = deliver_interrupt(st, &mut wm, v, fx);
                fx.clear();
                exit_of(r, st)?;
            }
            if st.activity == Activity::Halted || st.activity == Activity::WaitForSipi {
                return Err(Exit::Halted);
            }
            let mut wm = WalkMem {
                mem,
                platform: machine,
            };
            let r = step(st, &mut wm, fx);
            // (what the system semantics say needs nothing here: nothing is remembered, and the interrupts are
            // looked at often)
            fx.clear();
            exit_of(r, st)?;
            slice.done();
        }
        Ok(())
    }
}
