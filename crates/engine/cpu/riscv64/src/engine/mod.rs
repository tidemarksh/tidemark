//! The engines for RISC-V: what is RISC-V's in the shared interpreting engine ([`tm_engine::interp`]:
//! [`Interpreting`]) and in the shared translating one ([`tm_engine::dispatch`]). An SFENCE.VMA is the hart's own; the
//! remote fences SBI makes (RFENCE) reach every hart, as AArch64's TLBI does.

use tm_engine::interp::{Interpret, Said, Slice};
use tm_engine_api::{Exit, PhysMem};

use crate::arch::{Activity, ArchState};
use crate::step::{Step, SysEffect, step_checking};
use crate::tlb::{self, Tlb};
use crate::{Platform, Riscv64};

/// What the system semantics said, as the engines take it.
pub(crate) fn said(effects: &[SysEffect], out: &mut Vec<Said>) {
    for e in effects {
        out.push(match e {
            SysEffect::TlbFlushPage(va) => Said::Flush {
                page: Some(*va),
                broadcast: false,
            },
            SysEffect::TlbFlushAll
            | SysEffect::TlbFlushAsid(_)
            | SysEffect::TranslationChanged
            | SysEffect::AddressSpaceChanged
            | SysEffect::AccessChanged => Said::Flush {
                page: None,
                broadcast: false,
            },
            SysEffect::RemoteTlbFlush => Said::Flush {
                page: None,
                broadcast: true,
            },
            SysEffect::InterruptWindow => Said::Look,
            SysEffect::ModeChanged | SysEffect::CodeChanged => continue,
        });
    }
}

/// The interpreting engine for RISC-V.
pub type InterpEngine = tm_engine::interp::InterpEngine<Interpreting>;
pub type InterpVcpu = tm_engine::interp::InterpVcpu<Interpreting>;

/// RISC-V, as the interpreting engine sees it.
pub struct Interpreting;

/// What a RISC-V vCPU keeps for the interpreter.
#[derive(Default)]
pub struct InterpOwn {
    tlb: Tlb,
    fx: Vec<SysEffect>,
}

impl Interpret for Interpreting {
    type Isa = Riscv64;
    type Own = InterpOwn;
    const NAME: &'static str = "interp";
    const BROADCAST_TLBI: bool = true;

    fn at(st: &ArchState) -> u64 {
        st.pc
    }
    fn forget(own: &mut InterpOwn) {
        own.tlb.flush();
    }
    fn run(
        st: &mut ArchState,
        own: &mut InterpOwn,
        mem: &PhysMem,
        machine: &mut (dyn Platform + '_),
        slice: &mut Slice<'_>,
    ) -> Result<(), Exit> {
        if st.activity == Activity::Off {
            return Err(Exit::Halted);
        }
        let InterpOwn { tlb, fx } = own;
        let mut wm = tlb::TlbMem {
            mem,
            platform: machine,
            tlb,
            written: None,
        };
        while let Some(go) = slice.next() {
            if go.forget {
                wm.tlb.flush();
            }
            match step_checking(st, &mut wm, fx, go.look) {
                Step::Done => {}
                Step::Waiting | Step::Off => return Err(Exit::Halted),
                Step::Unsupported(what) => return Err(Exit::Unsupported { pc: st.pc, what }),
                Step::User(e) => return Err(crate::user::stop(&e)),
            }
            if !fx.is_empty() {
                said(fx, slice.said());
                fx.clear();
            }
            if slice.done() {
                wm.tlb.flush();
            }
        }
        Ok(())
    }
}
