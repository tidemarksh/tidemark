//! One instruction on an [`ArchState`]: the reference meaning of executing guest code, with the delivery of
//! exceptions and interrupts. As for the other instruction sets: an engine may run guest code any way it likes, but
//! what it produces where the guest can observe the state must equal what repeated [`step`] produces.

use crate::arch::{Activity, ArchState};
use crate::exc::{self, Exception};
use crate::exec::Exec;
use crate::mem::Memory;
use crate::ops::Flow;
use crate::sys::{self, Sys};

/// What the system semantics tell an engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysEffect {
    /// every remembered translation is invalid (SFENCE.VMA x0, x0)
    TlbFlushAll,
    /// the translations of one ASID are invalid (but those of global pages)
    TlbFlushAsid(u16),
    /// the translations of one page are invalid (its virtual address)
    TlbFlushPage(u64),
    /// the translation mode of `satp` changed: nothing remembered is valid
    TranslationChanged,
    /// `satp`'s table or ASID changed: what was remembered for the other address space is not valid, but the
    /// translations of global pages may be kept
    AddressSpaceChanged,
    /// `sstatus.SUM` or `MXR` changed: what S-mode may reach of U-mode's pages, and what loads may read
    AccessChanged,
    /// the privilege level, or the state of the floating-point or vector unit, or `senvcfg`, changed
    ModeChanged,
    /// the interrupt enables or the machine's interrupt registers changed: a pending interrupt may now be taken
    InterruptWindow,
    /// FENCE.I: code may have changed
    CodeChanged,
    /// every hart's remembered translations are invalid, and the others' must be forgotten before they go on (an SBI
    /// remote fence)
    RemoteTlbFlush,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// An instruction completed, or a trap was taken: execution continues at the new PC.
    Done,
    /// WFI: the processor waits for an interrupt (`activity` is `WaitForInterrupt`).
    Waiting,
    /// The processor is off (`activity` is `Off`).
    Off,
    /// Something the model does not have. The state is that before the instruction.
    Unsupported(String),
    /// For an operating system outside the processor ([`crate::Platform::user_only`]): the exception it would take to
    /// S-mode, not taken. PC is where its `sepc` would point (the instruction, ECALL's included), the state the
    /// program's ([`crate::user::stop`] makes the exit).
    User(Exception),
}

/// A synchronous exception the instruction at `pc` raises: taken to S-mode, or (an operating system outside the
/// processor) the stop.
fn raise<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, pc: u64, e: Exception) -> Step {
    if mem.platform().user_only() {
        st.pc = pc;
        st.reservation = None;
        return Step::User(e);
    }
    exc::raise(st, e, pc);
    Step::Done
}

/// The 32-bit instruction `raw` (of `len` bytes) stands for: itself, or a compressed instruction's expansion (`None`:
/// illegal).
pub fn decode(raw: u32, len: u32) -> Option<u32> {
    if len == 2 {
        crate::rvc::expand(raw as u16)
    } else {
        Some(raw)
    }
}

/// One instruction at PC (or the interrupt that is taken first).
pub fn step<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, fx: &mut Vec<SysEffect>) -> Step {
    step_checking(st, mem, fx, true)
}

/// [`step`], looking at the interrupt lines only when `interrupts` is set: an engine may look at them less often, as
/// long as a pending interrupt is taken within a bounded number of instructions (and at once after the enables or the
/// machine's interrupt registers changed, [`SysEffect::InterruptWindow`], and while waiting).
#[inline(never)]
pub fn step_checking<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    fx: &mut Vec<SysEffect>,
    interrupts: bool,
) -> Step {
    match st.activity {
        Activity::Off => return Step::Off,
        Activity::WaitForInterrupt | Activity::Running
            if interrupts || st.activity != Activity::Running =>
        {
            match sys::interrupts(st, mem) {
                sys::Interrupts::Wait => return Step::Waiting,
                sys::Interrupts::Taken => return Step::Done,
                sys::Interrupts::Run => {}
            }
        }
        _ => {}
    }
    let pc = st.pc;
    let (raw, len) = match mem.fetch(st, pc) {
        Ok(f) => f,
        Err(f) => return raise(st, mem, pc, Exception::from_fault(f)),
    };
    execute(st, mem, raw, len, fx)
}

/// The instruction `raw` (of `len` bytes), fetched from PC.
pub fn execute<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    raw: u32,
    len: u32,
    fx: &mut Vec<SysEffect>,
) -> Step {
    let pc = st.pc;
    let Some(i) = decode(raw, len) else {
        return raise(st, mem, pc, Exception::illegal(raw));
    };
    let next = pc.wrapping_add(len as u64);
    let (flow, raised) = {
        let mut e = Exec::new(st, mem, raw);
        let flow = crate::sem::exec(&mut e, i, len, pc);
        (flow, e.exc)
    };
    if let Some(e) = raised {
        return raise(st, mem, pc, e);
    }
    st.pc = match flow {
        Flow::Next => next,
        Flow::Branch(t) | Flow::Call(t) => t,
        Flow::CondBranch(c, t) => {
            if c {
                t
            } else {
                next
            }
        }
        Flow::CallInd(t) | Flow::Jump(t) | Flow::Ret(t) => t,
        Flow::Undefined => return raise(st, mem, pc, Exception::illegal(raw)),
        Flow::Other => {
            let r = if crate::fp::is_fp(i) {
                crate::fp::exec(st, mem, i)
            } else if crate::vec::is_vector(i) {
                crate::vec::exec(st, mem, i)
            } else if matches!(i & 0x7f, 0x73 | 0x0f | 0x2f) {
                sys::exec(st, mem, i, fx)
            } else {
                Sys::Illegal
            };
            match r {
                Sys::Next => next,
                Sys::Return => return Step::Done,
                Sys::Raise(e) => return raise(st, mem, pc, e),
                Sys::Wait => {
                    st.pc = next;
                    st.activity = Activity::WaitForInterrupt;
                    return Step::Waiting;
                }
                Sys::Off => {
                    st.pc = next;
                    st.activity = Activity::Off;
                    return Step::Off;
                }
                Sys::Illegal => return raise(st, mem, pc, Exception::illegal(raw)),
                Sys::Unsupported(what) => return Step::Unsupported(what),
            }
        }
    };
    Step::Done
}
