//! One instruction on an [`ArchState`]: the reference meaning of executing guest code, with the delivery of
//! exceptions and interrupts. As for x86 (`tm_cpu_x86_64::step`): an engine may run guest code any way it likes,
//! but what it produces where the guest can observe the state must equal what repeated [`step`] produces.

use crate::arch::{Activity, ArchState};
use crate::exc::{self, Exception, Kind};
use crate::exec::Exec;
use crate::mem::Memory;
use crate::ops::Flow;
use crate::sys::{self, Sys};

/// What the system semantics tell an engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysEffect {
    /// every remembered translation is invalid (TLBI VMALLE1, SCTLR_EL1 written)
    TlbFlushAll,
    /// the translations of one ASID are invalid
    TlbFlushAsid(u16),
    /// the translations of one page are invalid (its virtual address)
    TlbFlushPage(u64),
    /// a register of the translation (TCR_EL1, MAIR_EL1) changed: nothing remembered is valid
    TranslationChanged,
    /// a table base (TTBR0_EL1, TTBR1_EL1, with its ASID) changed: what was remembered for the other address space is
    /// not valid, but the translations of global pages may be kept (a TLB keeps them)
    AddressSpaceChanged,
    /// the exception level, the stack pointer in use, or the floating-point enable changed
    ModeChanged,
    /// the interrupt masks or the machine's interrupt registers changed: a pending interrupt may now be taken
    InterruptWindow,
    /// instruction caches were invalidated: code may have changed (IC IVAU, IC IALLU)
    CodeChanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// An instruction completed, or an exception or interrupt was taken: execution continues at the new PC.
    Done,
    /// WFI: the processor waits for an interrupt (`activity` is `WaitForInterrupt`).
    Waiting,
    /// The processor is off (`activity` is `Off`).
    Off,
    /// Something the model does not have. The state is that before the instruction.
    Unsupported(String),
    /// For an operating system outside the processor ([`crate::Platform::user_only`]): the exception it would take to
    /// EL1, not taken. PC is where its ELR_EL1 would point (the faulting instruction, or the next for SVC), PSTATE
    /// the program's ([`crate::user::stop`] makes the exit).
    User(Exception),
}

/// A synchronous exception the instruction raises: taken to EL1, or (an operating system outside the processor) the
/// stop, with PC `return_pc`, where ELR_EL1 would point.
fn raise<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    return_pc: u64,
    e: Exception,
) -> Step {
    if mem.platform().user_only() {
        st.pc = return_pc;
        st.exclusive = None;
        return Step::User(e);
    }
    exc::take(st, Kind::Sync, return_pc, Some(e));
    Step::Done
}

/// A branch target as the PC takes it (DDI 0487 AArch64.BranchAddr): with top-byte-ignore for the target's range,
/// the tag is replaced by the sign of bit 55.
pub fn branch_addr(st: &ArchState, target: u64) -> u64 {
    crate::mmu::untag(st, target)
}

/// One instruction at PC (or the interrupt that is taken first).
pub fn step<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, fx: &mut Vec<SysEffect>) -> Step {
    step_checking(st, mem, fx, true)
}

/// [`step`], looking at the interrupt lines only when `interrupts` is set: an engine may look at them less often,
/// as long as a pending interrupt is taken within a bounded number of instructions (and at once after the masks
/// or the machine's interrupt registers changed, [`SysEffect::InterruptWindow`], and while waiting).
///
/// (Kept out of the engines' loops: with the instruction's execution inside it, the interpreter runs about 10% faster
/// than with this inlined into the loop and the execution called from there.)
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
    if pc & 3 != 0 {
        let e = Exception {
            ec: exc::ec::PC_ALIGN,
            iss: 0,
            far: Some(pc),
        };
        return raise(st, mem, pc, e);
    }
    let i = match mem.fetch(st, pc) {
        Ok(i) => i,
        Err(f) => {
            let e = Exception::from_fault(f, st.pstate.el);
            return raise(st, mem, pc, e);
        }
    };
    execute(st, mem, i, fx)
}

/// The instruction `i`, fetched from PC.
pub fn execute<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
    fx: &mut Vec<SysEffect>,
) -> Step {
    let pc = st.pc;
    let next = pc.wrapping_add(4);
    let (flow, raised) = {
        let mut e = Exec::new(st, mem);
        let flow = crate::sem::exec(&mut e, i, pc);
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
        Flow::CallInd(t) | Flow::Jump(t) | Flow::Ret(t) => branch_addr(st, t),
        Flow::Undefined => return raise(st, mem, pc, Exception::undefined()),
        Flow::Other => {
            let r = if is_fp_simd(i) {
                crate::fp::exec(st, mem, i)
            } else {
                sys::exec(st, mem, i, fx)
            };
            match r {
                Sys::Next => next,
                Sys::Return => return Step::Done,
                Sys::Raise {
                    exc: e,
                    next: after,
                } => return raise(st, mem, if after { next } else { pc }, e),
                Sys::Wait => {
                    st.pc = next;
                    st.activity = Activity::WaitForInterrupt;
                    return Step::Waiting;
                }
                Sys::Undefined => return raise(st, mem, pc, Exception::undefined()),
                Sys::Unsupported(what) => return Step::Unsupported(what),
            }
        }
    };
    Step::Done
}

/// Whether `i` is a floating-point or SIMD instruction (data processing, or a load or store of SIMD registers).
pub fn is_fp_simd(i: u32) -> bool {
    let op0 = (i >> 25) & 0xf;
    // data processing, SIMD and floating point (x111); loads and stores (x1x0) with V (bit 26)
    op0 & 0b0111 == 0b0111 || (op0 & 0b0101 == 0b0100 && i >> 26 & 1 != 0)
}
