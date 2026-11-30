//! System instructions: exception generation (SVC, HVC, SMC, BRK), ERET, the system registers (MRS, MSR), PSTATE
//! (MSR immediate), hints (WFI, WFE, ...), and the maintenance instructions (DC, IC, TLBI, AT).
//!
//! The ID registers describe the processor this crate is: Armv8.0-A, the 64-bit execution state only at EL0 and
//! EL1, floating point and Advanced SIMD (no half precision), no cryptographic extension, the GICv3 system register
//! interface, 4 KiB translation granules only, 40-bit physical addresses, 16-bit ASIDs, no PMU.

use crate::arch::{Activity, ArchState, daif};
use crate::exc::{Exception, ec};
use crate::mem::{Memory, Priv};
use crate::mmu;
use crate::platform::{Call, CallOutcome, SysReg};
use crate::step::SysEffect;

/// What a system instruction leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sys {
    Next,
    /// ERET: on at the new PC (the state is taken already)
    Return,
    /// raise a synchronous exception; `next`: the return address is the next instruction (SVC), else this one
    Raise {
        exc: Exception,
        next: bool,
    },
    /// WFI: wait for an interrupt
    Wait,
    Undefined,
    /// something the model does not have
    Unsupported(String),
}

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

/// The system registers by name.
pub mod reg {
    use crate::platform::SysReg;
    const fn r(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> SysReg {
        SysReg::new(op0, op1, crn, crm, op2)
    }
    pub const NZCV: SysReg = r(3, 3, 4, 2, 0);
    pub const DAIF: SysReg = r(3, 3, 4, 2, 1);
    pub const FPCR: SysReg = r(3, 3, 4, 4, 0);
    pub const FPSR: SysReg = r(3, 3, 4, 4, 1);
    pub const CURRENT_EL: SysReg = r(3, 0, 4, 2, 2);
    pub const SPSEL: SysReg = r(3, 0, 4, 2, 0);
    pub const SP_EL0: SysReg = r(3, 0, 4, 1, 0);
    pub const SPSR_EL1: SysReg = r(3, 0, 4, 0, 0);
    pub const ELR_EL1: SysReg = r(3, 0, 4, 0, 1);
    pub const TPIDR_EL0: SysReg = r(3, 3, 13, 0, 2);
    pub const TPIDRRO_EL0: SysReg = r(3, 3, 13, 0, 3);
    pub const TPIDR_EL1: SysReg = r(3, 0, 13, 0, 4);
    pub const CONTEXTIDR_EL1: SysReg = r(3, 0, 13, 0, 1);
    pub const CTR_EL0: SysReg = r(3, 3, 0, 0, 1);
    pub const DCZID_EL0: SysReg = r(3, 3, 0, 0, 7);
    pub const MIDR_EL1: SysReg = r(3, 0, 0, 0, 0);
    pub const MPIDR_EL1: SysReg = r(3, 0, 0, 0, 5);
    pub const REVIDR_EL1: SysReg = r(3, 0, 0, 0, 6);
    pub const ID_AA64PFR0_EL1: SysReg = r(3, 0, 0, 4, 0);
    pub const ID_AA64DFR0_EL1: SysReg = r(3, 0, 0, 5, 0);
    pub const ID_AA64ISAR0_EL1: SysReg = r(3, 0, 0, 6, 0);
    pub const ID_AA64MMFR0_EL1: SysReg = r(3, 0, 0, 7, 0);
    pub const SCTLR_EL1: SysReg = r(3, 0, 1, 0, 0);
    pub const ACTLR_EL1: SysReg = r(3, 0, 1, 0, 1);
    pub const CPACR_EL1: SysReg = r(3, 0, 1, 0, 2);
    pub const TTBR0_EL1: SysReg = r(3, 0, 2, 0, 0);
    pub const TTBR1_EL1: SysReg = r(3, 0, 2, 0, 1);
    pub const TCR_EL1: SysReg = r(3, 0, 2, 0, 2);
    pub const AFSR0_EL1: SysReg = r(3, 0, 5, 1, 0);
    pub const AFSR1_EL1: SysReg = r(3, 0, 5, 1, 1);
    pub const ESR_EL1: SysReg = r(3, 0, 5, 2, 0);
    pub const FAR_EL1: SysReg = r(3, 0, 6, 0, 0);
    pub const PAR_EL1: SysReg = r(3, 0, 7, 4, 0);
    pub const MAIR_EL1: SysReg = r(3, 0, 10, 2, 0);
    pub const AMAIR_EL1: SysReg = r(3, 0, 10, 3, 0);
    pub const VBAR_EL1: SysReg = r(3, 0, 12, 0, 0);
    pub const ISR_EL1: SysReg = r(3, 0, 12, 1, 0);
    pub const CNTKCTL_EL1: SysReg = r(3, 0, 14, 1, 0);
    pub const CSSELR_EL1: SysReg = r(3, 2, 0, 0, 0);
    pub const CCSIDR_EL1: SysReg = r(3, 1, 0, 0, 0);
    pub const CLIDR_EL1: SysReg = r(3, 1, 0, 0, 1);
    pub const MDSCR_EL1: SysReg = r(2, 0, 0, 2, 2);
    pub const OSLAR_EL1: SysReg = r(2, 0, 1, 0, 4);
    pub const OSLSR_EL1: SysReg = r(2, 0, 1, 1, 4);
    pub const OSDLR_EL1: SysReg = r(2, 0, 1, 3, 4);
    pub const MDCCSR_EL0: SysReg = r(2, 3, 0, 1, 0);
    pub const MDCCINT_EL1: SysReg = r(2, 0, 0, 2, 0);
    pub const CNTFRQ_EL0: SysReg = r(3, 3, 14, 0, 0);
}

/// MIDR_EL1: implementer 0 (reserved for software use), architecture 0xf (described by the ID registers).
pub const MIDR: u64 = 0x000f_0000;
/// ID_AA64PFR0_EL1: EL0 and EL1 in the 64-bit state only, floating point and Advanced SIMD, GICv3 system registers;
/// CSV2 = 3 (CSV2_3) and CSV3 = 1: this processor does not execute speculatively, so neither branch targets and
/// history nor faulting loads leak through speculation (the fields' values permitted for Armv8.0 too). Linux then
/// does without kernel page table isolation and its Spectre-v2 and branch-history defences, whose trampolines cost
/// every system call.
pub const ID_AA64PFR0: u64 = 0x1300_0000_0100_0011;
/// ID_AA64DFR0_EL1: the Armv8 debug architecture, 2 breakpoints and 2 watchpoints, no PMU.
pub const ID_AA64DFR0: u64 = 0x0010_1006;
/// ID_AA64MMFR0_EL1: 40-bit physical addresses, 16-bit ASIDs, 4 KiB granules only.
pub const ID_AA64MMFR0: u64 = 0x0f00_0022;
/// CTR_EL0: 64-byte cache lines, PIPT instruction cache.
pub const CTR: u64 = 0x8444_c004;
/// DCZID_EL0: DC ZVA zeroes 64 bytes.
pub const DCZID: u64 = 4;
/// CLIDR_EL1: separate level 1 instruction and data caches.
pub const CLIDR: u64 = 0x0920_0003;
/// CCSIDR_EL1: 32 KiB, 4-way, 64-byte lines.
pub const CCSIDR: u64 = 0x000f_e01a;
/// The bytes DC ZVA zeroes.
pub const ZVA_BYTES: u64 = 64;

fn sctlr_bit(st: &ArchState, n: u32) -> bool {
    st.sys.sctlr_el1 >> n & 1 != 0
}

/// Whether floating point and SIMD (and FPCR, FPSR) are usable at the current level (CPACR_EL1.FPEN).
pub fn fp_enabled(st: &ArchState) -> bool {
    match st.sys.cpacr_el1 >> 20 & 3 {
        0b11 => true,
        0b01 => st.pstate.el == 1,
        _ => false,
    }
}

/// The exception a floating-point or SIMD instruction raises when CPACR_EL1.FPEN traps it.
pub fn fp_trap() -> Exception {
    Exception {
        ec: ec::FP_ACCESS,
        iss: 0,
        far: None,
    }
}

pub fn exec<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
    fx: &mut Vec<SysEffect>,
) -> Sys {
    if bits(i, 31, 24) == 0b1101_0100 {
        return exception_generation(st, mem, i);
    }
    if bits(i, 31, 25) == 0b110_1011 && bits(i, 24, 21) == 0b0100 {
        return eret(st, fx);
    }
    if bits(i, 31, 22) != 0b11_0101_0100 {
        return Sys::Undefined;
    }
    let l = bits(i, 21, 21) != 0;
    let op0 = bits(i, 20, 19);
    let op1 = bits(i, 18, 16);
    let crn = bits(i, 15, 12);
    let crm = bits(i, 11, 8);
    let op2 = bits(i, 7, 5);
    let rt = bits(i, 4, 0);
    match (op0, l) {
        (0b00, false) => match crn {
            0b0010 if rt == 31 => hint(mem, crm, op2),
            0b0100 if rt == 31 => pstate(st, op1, op2, crm, fx),
            _ => Sys::Undefined,
        },
        (0b01, false) => sys(st, mem, op1, crn, crm, op2, rt, fx),
        (0b10 | 0b11, _) => {
            let reg = SysReg(bits(i, 20, 5) as u16);
            if l {
                match read(st, mem, reg) {
                    Ok(v) => {
                        if rt != 31 {
                            st.x[rt as usize] = v;
                        }
                        Sys::Next
                    }
                    Err(s) => s,
                }
            } else {
                let v = if rt == 31 { 0 } else { st.x[rt as usize] };
                write(st, mem, reg, v, fx)
            }
        }
        _ => Sys::Undefined,
    }
}

fn exception_generation<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    let opc = bits(i, 23, 21);
    let imm = bits(i, 20, 5);
    let ll = bits(i, 1, 0);
    if bits(i, 4, 2) != 0 {
        return Sys::Undefined;
    }
    match (opc, ll) {
        (0b000, 0b01) => Sys::Raise {
            exc: Exception {
                ec: ec::SVC64,
                iss: imm,
                far: None,
            },
            next: true,
        },
        (0b000, 0b10 | 0b11) => {
            // no EL2 or EL3: at EL1 the machine's firmware interface answers, at EL0 the instruction is undefined
            if st.pstate.el == 0 {
                return Sys::Undefined;
            }
            let kind = if ll == 0b10 { Call::Hvc } else { Call::Smc };
            match mem.platform().call(kind, imm as u16, &mut st.x) {
                CallOutcome::Done => Sys::Next,
                CallOutcome::Undefined => Sys::Undefined,
                CallOutcome::Off => {
                    st.activity = Activity::Off;
                    Sys::Next
                }
            }
        }
        (0b001, 0b00) => Sys::Raise {
            exc: Exception {
                ec: ec::BRK64,
                iss: imm,
                far: None,
            },
            next: false,
        },
        _ => Sys::Undefined,
    }
}

fn eret(st: &mut ArchState, fx: &mut Vec<SysEffect>) -> Sys {
    if st.pstate.el == 0 {
        return Sys::Undefined;
    }
    let spsr = st.sys.spsr_el1;
    let elr = st.sys.elr_el1;
    if st.set_from_spsr(spsr).is_none() {
        return Sys::Unsupported(format!(
            "ERET to a mode this processor does not have (SPSR {spsr:#x})"
        ));
    }
    st.exclusive = None;
    st.pc = crate::step::branch_addr(st, elr);
    fx.push(SysEffect::ModeChanged);
    fx.push(SysEffect::InterruptWindow);
    Sys::Return
}

fn hint<M: Memory + ?Sized>(mem: &mut M, crm: u32, op2: u32) -> Sys {
    match (crm, op2) {
        // WFI: waits unless an interrupt is pending (masked or not). A program's, when its operating system is outside
        // the processor, goes on: arm64's Linux traps a program's WFI (SCTLR_EL1.nTWI clear) and skips it
        // (wfi_handler); the system takes its interrupts when they stop the run.
        (0, 0b011) => {
            let p = mem.platform();
            if p.user_only() || p.irq_pending() || p.fiq_pending() {
                Sys::Next
            } else {
                Sys::Wait
            }
        }
        // NOP, YIELD, WFE (an event may always be assumed: on as for a spin), SEV, SEVL, and every hint this
        // processor does not have
        _ => Sys::Next,
    }
}

fn pstate(st: &mut ArchState, op1: u32, op2: u32, crm: u32, fx: &mut Vec<SysEffect>) -> Sys {
    match (op1, op2) {
        (0b000, 0b101) => {
            if st.pstate.el == 0 {
                return Sys::Undefined;
            }
            st.pstate.spsel = crm & 1 != 0;
            fx.push(SysEffect::ModeChanged);
        }
        (0b011, 0b110) | (0b011, 0b111) => {
            // EL0 only with SCTLR_EL1.UMA
            if st.pstate.el == 0 && !sctlr_bit(st, 9) {
                return Sys::Undefined;
            }
            let bits = (crm & 0xf) << 6;
            if op2 == 0b110 {
                st.pstate.daif |= bits;
            } else {
                st.pstate.daif &= !bits;
                fx.push(SysEffect::InterruptWindow);
            }
        }
        _ => return Sys::Undefined,
    }
    Sys::Next
}

#[allow(clippy::too_many_arguments)]
fn sys<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    op1: u32,
    crn: u32,
    crm: u32,
    op2: u32,
    rt: u32,
    fx: &mut Vec<SysEffect>,
) -> Sys {
    let v = if rt == 31 { 0 } else { st.x[rt as usize] };
    let el0 = st.pstate.el == 0;
    match (op1, crn, crm, op2) {
        // DC ZVA: zero the 64-byte block (EL0 with SCTLR_EL1.DZE)
        (3, 7, 4, 1) => {
            if el0 && !sctlr_bit(st, 14) {
                return Sys::Undefined;
            }
            let at = v & !(ZVA_BYTES - 1);
            if let Err(f) = mem.write(st, at, &[0u8; ZVA_BYTES as usize], Priv::Current) {
                // (FAR is the address the instruction named)
                let mut e = Exception::from_fault(f, st.pstate.el);
                e.far = Some(v);
                return Sys::Raise {
                    exc: e,
                    next: false,
                };
            }
            Sys::Next
        }
        // DC CVAC, CVAU, CIVAC (EL0 with SCTLR_EL1.UCI), IC IVAU: caches are not modelled; IC IVAU tells an engine
        // that code may have changed
        (3, 7, 10, 1) | (3, 7, 11, 1) | (3, 7, 14, 1) | (3, 7, 5, 1) => {
            if el0 && !sctlr_bit(st, 26) {
                return Sys::Undefined;
            }
            if (crm, op2) == (5, 1) {
                fx.push(SysEffect::CodeChanged);
            }
            Sys::Next
        }
        _ if el0 => Sys::Undefined,
        // DC IVAC, ISW, CSW, CISW; IC IALLUIS, IALLU
        (0, 7, 6, 1) | (0, 7, 6, 2) | (0, 7, 10, 2) | (0, 7, 14, 2) => Sys::Next,
        (0, 7, 1, 0) | (0, 7, 5, 0) => {
            fx.push(SysEffect::CodeChanged);
            Sys::Next
        }
        // AT S1E1R, S1E1W, S1E0R, S1E0W: the translation into PAR_EL1
        (0, 7, 8, 0..=3) => {
            let write = op2 & 1 != 0;
            let user = op2 >= 2;
            st.sys.par_el1 = mmu::at(st, mem, v, write, user);
            Sys::Next
        }
        // TLBI (EL1&0 regime, inner shareable or not)
        (0, 8, 3 | 7, _) => {
            fx.push(match op2 {
                0 => SysEffect::TlbFlushAll,
                2 => SysEffect::TlbFlushAsid((v >> 48) as u16),
                // (VA[55:12] in the operand's bits 43..0; the upper bits as bit 55 says, as the addresses of the
                // translations are)
                _ => SysEffect::TlbFlushPage(((v << 20) as i64 >> 8) as u64 & !0xfff),
            });
            Sys::Next
        }
        _ => Sys::Undefined,
    }
}

/// The ID register space (op0 3, op1 0, CRn 0, CRm 1..7): unallocated registers there read as zero.
fn id_space(reg: SysReg) -> bool {
    reg.op0() == 3 && reg.op1() == 0 && reg.crn() == 0 && (1..=7).contains(&reg.crm())
}

/// Whether EL0 may reach the timer register `reg` (CNTKCTL_EL1).
fn timer_el0(st: &ArchState, reg: SysReg) -> bool {
    let k = st.sys.cntkctl_el1;
    match (reg.crm(), reg.op2()) {
        // CNTFRQ_EL0: with either counter
        (0, 0) => k & 3 != 0,
        // CNTPCT_EL0, CNTVCT_EL0
        (0, 1) => k & 1 != 0,
        (0, 2) => k & 2 != 0,
        // the physical timer, the virtual timer
        (2, _) => k >> 9 & 1 != 0,
        (3, _) => k >> 8 & 1 != 0,
        _ => false,
    }
}

/// A register the machine provides: the generic timer (op0 3, op1 3, CRn 14) and the GIC CPU interface.
/// A register the machine provides (the generic timer's, the GIC's CPU interface's).
pub fn machine_reg(reg: SysReg) -> bool {
    let timer = reg.op0() == 3 && reg.op1() == 3 && reg.crn() == 14;
    let icc = reg.op0() == 3
        && reg.op1() == 0
        && ((reg.crn() == 12 && reg.crm() >= 8)
            || (reg.crn() == 4 && reg.crm() == 6 && reg.op2() == 0));
    timer || icc
}

pub fn read<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, reg: SysReg) -> Result<u64, Sys> {
    use reg::*;
    let el0 = st.pstate.el == 0;
    if machine_reg(reg) {
        if el0 && !(reg.op1() == 3 && timer_el0(st, reg)) {
            return Err(Sys::Undefined);
        }
        return mem.platform().sysreg_read(reg).ok_or(Sys::Undefined);
    }
    let v = match reg {
        NZCV => st.pstate.nzcv as u64,
        DAIF => {
            if el0 && !sctlr_bit(st, 9) {
                return Err(Sys::Undefined);
            }
            st.pstate.daif as u64
        }
        FPCR | FPSR => {
            if !fp_enabled(st) {
                return Err(Sys::Raise {
                    exc: fp_trap(),
                    next: false,
                });
            }
            if reg == FPCR {
                st.fpcr as u64
            } else {
                st.fpsr as u64
            }
        }
        TPIDR_EL0 => st.sys.tpidr_el0,
        TPIDRRO_EL0 => st.sys.tpidrro_el0,
        // EL0 with SCTLR_EL1.UCT
        CTR_EL0 => {
            if el0 && !sctlr_bit(st, 15) {
                return Err(Sys::Undefined);
            }
            CTR
        }
        DCZID_EL0 => DCZID | if el0 && !sctlr_bit(st, 14) { 1 << 4 } else { 0 },
        _ if el0 => return Err(Sys::Undefined),
        CURRENT_EL => (st.pstate.el as u64) << 2,
        SPSEL => st.pstate.spsel as u64,
        SP_EL0 => {
            if !st.pstate.spsel {
                return Err(Sys::Undefined);
            }
            st.sp_el0
        }
        SPSR_EL1 => st.sys.spsr_el1,
        ELR_EL1 => st.sys.elr_el1,
        TPIDR_EL1 => st.sys.tpidr_el1,
        CONTEXTIDR_EL1 => st.sys.contextidr_el1,
        MIDR_EL1 => MIDR,
        MPIDR_EL1 => st.sys.mpidr_el1,
        REVIDR_EL1 => 0,
        ID_AA64PFR0_EL1 => ID_AA64PFR0,
        ID_AA64DFR0_EL1 => ID_AA64DFR0,
        ID_AA64MMFR0_EL1 => ID_AA64MMFR0,
        _ if id_space(reg) => 0,
        SCTLR_EL1 => st.sys.sctlr_el1,
        ACTLR_EL1 => 0,
        CPACR_EL1 => st.sys.cpacr_el1,
        TTBR0_EL1 => st.sys.ttbr0_el1,
        TTBR1_EL1 => st.sys.ttbr1_el1,
        TCR_EL1 => st.sys.tcr_el1,
        AFSR0_EL1 => st.sys.afsr0_el1,
        AFSR1_EL1 => st.sys.afsr1_el1,
        ESR_EL1 => st.sys.esr_el1,
        FAR_EL1 => st.sys.far_el1,
        PAR_EL1 => st.sys.par_el1,
        MAIR_EL1 => st.sys.mair_el1,
        AMAIR_EL1 => st.sys.amair_el1,
        VBAR_EL1 => st.sys.vbar_el1,
        ISR_EL1 => {
            let p = mem.platform();
            ((p.irq_pending() as u64) << 7) | ((p.fiq_pending() as u64) << 6)
        }
        CNTKCTL_EL1 => st.sys.cntkctl_el1,
        CSSELR_EL1 => st.sys.csselr_el1,
        CCSIDR_EL1 => CCSIDR,
        CLIDR_EL1 => CLIDR,
        MDSCR_EL1 => st.sys.mdscr_el1,
        OSLSR_EL1 => st.sys.oslsr_el1,
        OSDLR_EL1 | MDCCSR_EL0 | MDCCINT_EL1 => 0,
        // the breakpoint and watchpoint registers (DBGBVR, DBGBCR, DBGWVR, DBGWCR): none takes effect
        _ if reg.op0() == 2 && reg.op1() == 0 && reg.crn() == 0 && (4..=7).contains(&reg.op2()) => {
            0
        }
        _ => return Err(Sys::Undefined),
    };
    Ok(v)
}

pub fn write<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    reg: SysReg,
    v: u64,
    fx: &mut Vec<SysEffect>,
) -> Sys {
    use reg::*;
    let el0 = st.pstate.el == 0;
    if machine_reg(reg) {
        if el0 && !(reg.op1() == 3 && timer_el0(st, reg)) {
            return Sys::Undefined;
        }
        return match mem.platform().sysreg_write(reg, v) {
            Some(()) => {
                fx.push(SysEffect::InterruptWindow);
                Sys::Next
            }
            None => Sys::Undefined,
        };
    }
    match reg {
        NZCV => st.pstate.nzcv = v as u32 & 0xf000_0000,
        DAIF => {
            if el0 && !sctlr_bit(st, 9) {
                return Sys::Undefined;
            }
            st.pstate.daif = v as u32 & 0x3c0;
            fx.push(SysEffect::InterruptWindow);
        }
        FPCR | FPSR => {
            if !fp_enabled(st) {
                return Sys::Raise {
                    exc: fp_trap(),
                    next: false,
                };
            }
            if reg == FPCR {
                st.fpcr = v as u32 & 0x07ff_ff00;
            } else {
                st.fpsr = v as u32 & 0xf800_009f;
            }
        }
        TPIDR_EL0 => st.sys.tpidr_el0 = v,
        _ if el0 => return Sys::Undefined,
        SPSEL => {
            st.pstate.spsel = v & 1 != 0;
            fx.push(SysEffect::ModeChanged);
        }
        SP_EL0 => {
            if !st.pstate.spsel {
                return Sys::Undefined;
            }
            st.sp_el0 = v;
        }
        SPSR_EL1 => st.sys.spsr_el1 = v,
        ELR_EL1 => st.sys.elr_el1 = v,
        TPIDRRO_EL0 => st.sys.tpidrro_el0 = v,
        TPIDR_EL1 => st.sys.tpidr_el1 = v,
        CONTEXTIDR_EL1 => st.sys.contextidr_el1 = v & 0xffff_ffff,
        SCTLR_EL1 => {
            // RES1 bits of Armv8.0 stay set
            st.sys.sctlr_el1 = v | 0x30d0_0800;
            fx.push(SysEffect::TlbFlushAll);
            fx.push(SysEffect::ModeChanged);
        }
        ACTLR_EL1 => {}
        CPACR_EL1 => {
            st.sys.cpacr_el1 = v & (3 << 20);
            fx.push(SysEffect::ModeChanged);
        }
        TTBR0_EL1 => {
            st.sys.ttbr0_el1 = v;
            fx.push(SysEffect::AddressSpaceChanged);
        }
        TTBR1_EL1 => {
            st.sys.ttbr1_el1 = v;
            fx.push(SysEffect::AddressSpaceChanged);
        }
        TCR_EL1 | MAIR_EL1 => {
            match reg {
                TCR_EL1 => st.sys.tcr_el1 = v,
                _ => st.sys.mair_el1 = v,
            }
            fx.push(SysEffect::TranslationChanged);
        }
        AFSR0_EL1 => st.sys.afsr0_el1 = v,
        AFSR1_EL1 => st.sys.afsr1_el1 = v,
        ESR_EL1 => st.sys.esr_el1 = v & 0xffff_ffff,
        FAR_EL1 => st.sys.far_el1 = v,
        PAR_EL1 => st.sys.par_el1 = v,
        AMAIR_EL1 => st.sys.amair_el1 = v,
        VBAR_EL1 => st.sys.vbar_el1 = v & !0x7ff,
        CNTKCTL_EL1 => st.sys.cntkctl_el1 = v & 0x3ff,
        CSSELR_EL1 => st.sys.csselr_el1 = v & 0xf,
        MDSCR_EL1 => st.sys.mdscr_el1 = v,
        // OSLAR_EL1: the OS lock
        OSLAR_EL1 => st.sys.oslsr_el1 = 0b1000 | ((v & 1) << 1),
        OSDLR_EL1 | MDCCINT_EL1 => {}
        _ if reg.op0() == 2 && reg.op1() == 0 && reg.crn() == 0 && (4..=7).contains(&reg.op2()) => {
        }
        _ => return Sys::Undefined,
    }
    Sys::Next
}

/// What [`interrupts`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupts {
    /// the processor waits on (WFI, nothing pending)
    Wait,
    /// an interrupt was taken: the processor is at its vector
    Taken,
    /// nothing to take: the processor runs its next instruction
    Run,
}

/// Wake a waiting processor whose interrupt is pending; take the interrupt if it is not masked.
pub fn interrupts<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M) -> Interrupts {
    let p = mem.platform();
    let (irq, fiq) = (p.irq_pending(), p.fiq_pending());
    if st.activity == Activity::WaitForInterrupt {
        if !(irq || fiq) {
            return Interrupts::Wait;
        }
        st.activity = Activity::Running;
    }
    let pc = st.pc;
    if fiq && st.pstate.daif & daif::F == 0 {
        crate::exc::take(st, crate::exc::Kind::Fiq, pc, None);
        Interrupts::Taken
    } else if irq && st.pstate.daif & daif::I == 0 {
        crate::exc::take(st, crate::exc::Kind::Irq, pc, None);
        Interrupts::Taken
    } else {
        Interrupts::Run
    }
}
