//! One instruction on an `ArchState`: the reference meaning of executing guest code, and the delivery of
//! exceptions and interrupts.
//!
//! An engine may execute guest code any way it likes; what it produces at the points where the guest can observe
//! the state must equal what repeated [`step`] produces. The delivery functions are also what an engine calls at
//! those points with the `ArchState` it has filled.

use crate::arch::{Activity, ArchState, rflags};
use crate::effect::{Exception, SysEffect};
use crate::exec::Exec;
use crate::linmem::LinearMem;
use crate::ops::Flow;
use crate::sem;
use crate::sys::exc::{self, Kind};
use crate::sys::insn::{self, SysFlow};
use iced_x86::{Decoder, DecoderError, DecoderOptions, Instruction};

/// How one step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// An instruction completed, or an exception it raised was delivered: execution continues at the new RIP.
    Done,
    /// HLT completed: the processor waits for an interrupt (`activity` is `Halted`).
    Halted,
    /// A triple fault: the processor shut down (`activity` is `Shutdown`).
    Shutdown,
    /// Something the model does not have. The state is that before the instruction.
    Unsupported(String),
    /// For an operating system outside the processor ([`crate::Platform::user_only`]): what it takes, which is not
    /// delivered.
    User(UserStop),
}

/// What a processor whose operating system is outside it stops for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserStop {
    /// SYSCALL, with the instruction's own effects: RCX the next instruction's address, R11 RFLAGS, RIP the next
    /// instruction (as the system's entry finds them).
    Syscall,
    /// An exception, with RIP where its delivery would have saved it (the faulting instruction for a fault); a page
    /// fault's address is also in CR2, as its delivery would have written it.
    Exception(Exception),
    /// INT n, INT3 or INTO (`vector`), with RIP after the instruction, whose length is `len`. Which of them a program
    /// may use is the system's (on x86, the gates' privilege in its IDT): it may take one as #GP at the instruction.
    SoftInt { vector: u8, len: u8 },
}

/// A software interrupt (INT n, INT3, INTO: vector `v`, the instruction from `here` to `next`) when the operating
/// system is outside the processor: the stop, after the instruction.
pub(crate) fn soft_int_stop(st: &mut ArchState, v: u8, here: u64, next: u64) -> Step {
    st.rip = next;
    Step::User(UserStop::SoftInt {
        vector: v,
        len: next.wrapping_sub(here) as u8,
    })
}

/// An instruction's software interrupt: delivered, or (an operating system outside the processor) the stop.
fn soft_int<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    v: u8,
    kind: Kind,
    here: u64,
    next: u64,
    fx: &mut Vec<SysEffect>,
) -> Step {
    if mem.platform().user_only() {
        return soft_int_stop(st, v, here, next);
    }
    match exc::deliver(st, mem, v, None, next, kind) {
        Ok(()) => {
            fx.push(SysEffect::ModeChanged);
            Step::Done
        }
        Err(e) => deliver_exception(st, mem, e, fx),
    }
}

/// Decode the instruction at RIP (64-bit code).
pub fn decode<L: LinearMem>(st: &ArchState, mem: &mut L) -> Result<Instruction, Exception> {
    let ip = st.rip;
    loop {
        let mut buf = [0u8; 15];
        let n = mem.fetch(st, ip, &mut buf)?;
        let mut d = Decoder::with_ip(64, &buf[..n], ip, DecoderOptions::NONE);
        let i = d.decode();
        if i.is_invalid() {
            if d.last_error() == DecoderError::NoMoreBytes && n < 15 {
                // the instruction runs into a page that cannot be fetched: that fetch is the fault
                mem.probe(
                    st,
                    ip.wrapping_add(n as u64),
                    1,
                    crate::effect::Access::Execute,
                    false,
                )?;
                // ... unless another processor has mapped the page since the fetch: the bytes are fetched again
                // (seen in a compiler with 16 threads: an instruction across two pages got #UD)
                continue;
            }
            return Err(Exception::ud());
        }
        return Ok(i);
    }
}

/// Deliver an exception raised by the instruction at `st.rip` (the state is that before the instruction). An
/// exception while delivering follows the x86 rules: the second one is delivered instead, or the two combine into
/// #DF; an exception while delivering #DF is a triple fault.
pub fn deliver_exception<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    e: Exception,
    fx: &mut Vec<SysEffect>,
) -> Step {
    deliver_event(st, mem, e, st.rip, Kind::Exception, fx)
}

/// Deliver an external interrupt at an instruction boundary. The caller has checked that interrupts can be taken
/// (RFLAGS.IF set, no interrupt shadow) and has acknowledged the vector with the machine. A halted processor
/// resumes.
pub fn deliver_interrupt<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    vector: u8,
    fx: &mut Vec<SysEffect>,
) -> Step {
    st.activity = Activity::Running;
    deliver_event(
        st,
        mem,
        Exception::new(vector, None),
        st.rip,
        Kind::External,
        fx,
    )
}

fn deliver_event<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    e: Exception,
    ret: u64,
    kind: Kind,
    fx: &mut Vec<SysEffect>,
) -> Step {
    use Exception as E;
    if e.vector == E::UNMODELLED {
        return Step::Unsupported(format!(
            "{:#x}: a call gate, a task switch or virtual-8086 mode (to {:#x})",
            st.rip,
            e.cr2.unwrap_or(0)
        ));
    }
    if mem.platform().user_only() {
        if let Some(a) = e.cr2 {
            st.sys.cr2 = a;
        }
        st.rip = ret;
        return Step::User(UserStop::Exception(e));
    }
    let class = |v: u8| match v {
        E::DE | E::TS | E::NP | E::SS | E::GP => 1,
        E::PF => 2,
        _ => 0,
    };
    let rip = st.rip;
    let (mut v, mut code, mut kind, mut ret) = (e.vector, e.error_code, kind, ret);
    if let Some(a) = e.cr2 {
        st.sys.cr2 = a;
    }
    for _ in 0..3 {
        let e2 = match crate::legacy::deliver(st, mem, v, code, ret, kind) {
            Ok(()) => {
                fx.push(SysEffect::ModeChanged);
                return Step::Done;
            }
            Err(e2) => e2,
        };
        if let Some(a) = e2.cr2 {
            st.sys.cr2 = a;
        }
        if v == E::DF {
            break;
        }
        let (c1, c2) = (class(v), class(e2.vector));
        if kind != Kind::External && ((c1 == 1 && c2 == 1) || (c1 == 2 && c2 >= 1)) {
            v = E::DF;
            code = Some(0);
        } else {
            v = e2.vector;
            code = e2.error_code;
        }
        // the second exception is a fault of the delivery: it is delivered for the same instruction
        kind = Kind::Exception;
        ret = rip;
    }
    st.activity = Activity::Shutdown;
    Step::Shutdown
}

/// Execute the instruction at RIP, delivering the exception it raises if it raises one. What the instruction
/// changed that an engine may have cached something about is appended to `fx`.
/// The instruction is atomic with respect to other processors: a LOCK prefix, or XCHG with a memory operand.
pub fn is_locked(i: &iced_x86::Instruction) -> bool {
    i.has_lock_prefix()
        || (i.mnemonic() == iced_x86::Mnemonic::Xchg
            && (0..i.op_count()).any(|k| i.op_kind(k) == iced_x86::OpKind::Memory))
}

pub fn step<L: LinearMem>(st: &mut ArchState, mem: &mut L, fx: &mut Vec<SysEffect>) -> Step {
    if !st.long_mode_code() {
        return crate::legacy::step(st, mem, fx);
    }
    let i = match decode(st, mem) {
        Ok(i) => i,
        Err(e) => return deliver_exception(st, mem, e, fx),
    };
    step_decoded(st, mem, &i, fx)
}

/// [`step`] for a caller that has the decoded instruction at RIP already (64-bit code; the caller answers for `i`
/// being what the bytes at RIP decode to now).
pub fn step_decoded<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    i: &Instruction,
    fx: &mut Vec<SysEffect>,
) -> Step {
    step_known(st, mem, i, insn::is_sys_cached(i), fx)
}

/// [`step_decoded`] for a caller that also knows whether `i` is a system instruction (`insn::is_sys_cached`).
pub fn step_known<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    i: &Instruction,
    sys: bool,
    fx: &mut Vec<SysEffect>,
) -> Step {
    run(st, mem, i, sys, fx, None, u64::MAX)
}

/// The shared semantics (or the system instructions) on code that is not 64-bit: `ea` is the linear address of the
/// memory operand, computed and checked by `legacy.rs`; RIP wraps at `ip_mask`.
pub(crate) fn exec_with<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    i: &Instruction,
    fx: &mut Vec<SysEffect>,
    ea: Option<u64>,
    ip_mask: u64,
) -> Step {
    run(st, mem, i, insn::is_sys_cached(i), fx, ea, ip_mask)
}

fn run<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    i: &Instruction,
    sys: bool,
    fx: &mut Vec<SysEffect>,
    ea: Option<u64>,
    ip_mask: u64,
) -> Step {
    let i = *i;
    let here = st.rip;
    let next = i.next_ip() & ip_mask;
    let shadow_before = st.interrupt_shadow;
    let if_before = st.rflags & rflags::IF;

    let result = if sys {
        if i.mnemonic() == iced_x86::Mnemonic::Syscall && mem.platform().user_only() {
            // (as the instruction does before it jumps to the system's entry: sys/exc.rs)
            (st.gpr[crate::arch::gpr::RCX], st.gpr[crate::arch::gpr::R11]) =
                exc::syscall_saves(st.rflags, next);
            st.rip = next;
            return Step::User(UserStop::Syscall);
        }
        let mut it = Exec::new(st, mem);
        it.legacy_ea = ea;
        let flow = insn::exec(&mut it, &i);
        fx.append(&mut it.effects);
        match flow {
            SysFlow::Next => {
                st.rip = next;
                Step::Done
            }
            SysFlow::Jump => {
                fx.push(SysEffect::ModeChanged);
                Step::Done
            }
            SysFlow::Halt => {
                st.rip = next;
                Step::Halted
            }
            SysFlow::Fault(e) => return deliver_exception(st, mem, e, fx),
            SysFlow::SoftInt(v, kind) => return soft_int(st, mem, v, kind, here, next, fx),
            SysFlow::Stop(what) => {
                return Step::Unsupported(format!("{:#x}: {}: {}", here, i, what));
            }
        }
    } else {
        // A locked instruction stores only if the memory still holds what it read; if another processor came
        // between, it is executed again from the state it started in.
        let locked = is_locked(&i);
        let mut unfinished;
        let (flow, fault) = loop {
            let before = locked.then(|| st.clone());
            let mut it = Exec::new(st, mem);
            it.legacy_ea = ea;
            it.locked = locked.then(Default::default);
            let flow = sem::exec(&mut it, &i);
            let fault = it.fault.take();
            unfinished = it.again;
            let again = fault.is_none() && it.locked.is_some_and(|l| l.interfered);
            fx.append(&mut it.effects);
            if again {
                *st = before.unwrap();
                continue;
            }
            break (flow, fault);
        };
        if let Some(e) = fault {
            return deliver_exception(st, mem, e, fx);
        }
        match flow {
            // (a repeated string instruction that has iterations left stays the next instruction)
            Flow::Next => st.rip = if unfinished { here } else { next },
            Flow::Jump(t) | Flow::Call(t) => st.rip = t & ip_mask,
            Flow::JumpInd(t) | Flow::CallInd(t) | Flow::Ret(t) => st.rip = t & ip_mask,
            Flow::Branch(c, t) => st.rip = if c { t & ip_mask } else { next },
            Flow::Syscall | Flow::Halt => {
                return Step::Unsupported(format!(
                    "{:#x}: {} reached the shared semantics",
                    here, i
                ));
            }
            Flow::Unsupported => {
                return Step::Unsupported(format!("{:#x}: {} is not implemented", here, i));
            }
            Flow::Exception(v, code) => {
                let code = if matches!(v, 8 | 10..=14 | 17) {
                    Some(code)
                } else {
                    None
                };
                return deliver_exception(st, mem, Exception::new(v, code), fx);
            }
        }
        Step::Done
    };
    // the shadow set by the previous instruction covered this one
    if shadow_before {
        st.interrupt_shadow = false;
    }
    if shadow_before || (st.rflags & rflags::IF) != if_before {
        fx.push(SysEffect::InterruptWindow);
    }
    result
}
