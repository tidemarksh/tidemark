//! The engines for RISC-V: what is RISC-V's in the shared translating engine ([`tm_engine::dispatch`]: [`Rv`], and
//! the search for a function's code, [`RvCode`]) and in the shared interpreting one ([`tm_engine::interp`]:
//! [`Interpreting`]). Code that has not run often enough, and the instructions units leave to the reference (the
//! privileged ones, the vector ones), run by the reference meaning (`crate::step`) on the reference's remembered
//! translations ([`crate::tlb`]). An SFENCE.VMA is the hart's own; the remote fences SBI makes (RFENCE) reach every
//! hart, as AArch64's TLBI does.

mod blocks;
pub mod fast;
pub mod glue;
pub mod lower;
pub mod rt;
mod rv;
mod switch;
pub mod vec;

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

pub use rv::Rv;
pub use tm_engine::dispatch::HOT;
pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

/// An instruction as units keep it: its bits as fetched (a compressed one's 16 bits, the upper half zero), from which
/// its length follows.
pub type Unit = tm_engine::unit::Unit<u32>;
pub type Block = tm_engine::unit::Block<u32>;

/// The 32-bit instruction `raw` stands for, and its length; `None` for an illegal compressed one.
pub fn decode(raw: u32) -> Option<(u32, u32)> {
    let len = crate::rvc::length(raw as u16);
    crate::step::decode(raw, len).map(|i| (i, len))
}

/// SRET: the end of a path (what follows it is not reached from it).
pub(crate) const SRET: u32 = 0x1020_0073;

/// RISC-V's instructions, at U-mode or S-mode.
pub struct RvCode;

impl Insns for RvCode {
    type Insn = u32;
    fn next(&self, at: u64, i: &u32) -> u64 {
        at.wrapping_add(crate::rvc::length(*i as u16) as u64)
    }
    fn flow(&self, at: u64, i: &u32) -> Flow {
        use crate::probe::Kind;
        let Some((insn, len)) = decode(*i) else {
            return Flow::End;
        };
        if lower::translated_other(insn) {
            return Flow::Next;
        }
        match crate::probe::probe(insn, len, at).kind {
            Kind::Next => Flow::Next,
            Kind::Call(t) => Flow::Call(Some(t)),
            Kind::CallInd => Flow::Call(None),
            Kind::Branch(t) => Flow::Branch(t),
            Kind::CondBranch(t) => Flow::CondBranch(t),
            Kind::Jump => Flow::Jump,
            Kind::Ret | Kind::Undefined => Flow::End,
            Kind::Other => Flow::Reference {
                falls_through: insn != SRET,
            },
        }
    }
    /// a zero parcel (an illegal instruction: C.UNIMP)
    fn is_padding(&self, i: &u32) -> bool {
        *i == 0
    }
    fn jump_table(
        &self,
        insns: &std::collections::BTreeMap<u64, u32>,
        at: u64,
        jump: &u32,
        entry: u64,
        read32: &mut dyn FnMut(u64) -> Option<u32>,
    ) -> Vec<u64> {
        switch::jump_table(insns, at, *jump, entry, read32)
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
