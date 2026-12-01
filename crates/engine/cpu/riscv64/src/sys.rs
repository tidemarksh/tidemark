//! System instructions: the CSRs (Zicsr, the counters of Zicntr and Zihpm, the S-mode CSRs, Sstc's comparator),
//! ECALL (from U-mode a trap, from S-mode a call to the machine: SBI), EBREAK, SRET, WFI, SFENCE.VMA and Svinval's
//! forms, FENCE.I, Zimop's may-be-operations, Zawrs, AMOCAS.Q; and the taking of interrupts.

use crate::arch::{Activity, ArchState, irq, level, sstatus};
use crate::exc::{self, Exception, INTERRUPT, cause};
use crate::mem::{Memory, as_store};
use crate::platform::{CallOutcome, csr as mcsr};
use crate::step::SysEffect;

/// What a system instruction leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sys {
    Next,
    /// SRET: on at the new PC (the state is taken already)
    Return,
    /// raise a synchronous exception (at this instruction: `sepc` is its address)
    Raise(Exception),
    /// WFI: wait for an interrupt
    Wait,
    /// the hart stopped itself (SBI's HART_STOP)
    Off,
    Illegal,
    /// something the model does not have
    Unsupported(String),
}

/// CSR numbers.
pub mod csr {
    pub const FFLAGS: u16 = 0x001;
    pub const FRM: u16 = 0x002;
    pub const FCSR: u16 = 0x003;
    pub const VSTART: u16 = 0x008;
    pub const VXSAT: u16 = 0x009;
    pub const VXRM: u16 = 0x00a;
    pub const VCSR: u16 = 0x00f;
    pub const SSTATUS: u16 = 0x100;
    pub const SIE: u16 = 0x104;
    pub const STVEC: u16 = 0x105;
    pub const SCOUNTEREN: u16 = 0x106;
    pub const SENVCFG: u16 = 0x10a;
    pub const SSCRATCH: u16 = 0x140;
    pub const SEPC: u16 = 0x141;
    pub const SCAUSE: u16 = 0x142;
    pub const STVAL: u16 = 0x143;
    pub const SIP: u16 = 0x144;
    pub const STIMECMP: u16 = 0x14d;
    pub const SATP: u16 = 0x180;
    pub const CYCLE: u16 = 0xc00;
    pub const TIME: u16 = 0xc01;
    pub const INSTRET: u16 = 0xc02;
    pub const HPMCOUNTER31: u16 = 0xc1f;
    pub const VL: u16 = 0xc20;
    pub const VTYPE: u16 = 0xc21;
    pub const VLENB: u16 = 0xc22;
    pub const SCOUNTOVF: u16 = 0xda0;
}

/// VLEN in bytes.
pub const VLEN_BYTES: u64 = 16;

/// The bits of `senvcfg` software may write: FIOM, CBIE, CBCFE, CBZE, PMM.
const SENVCFG_WRITABLE: u64 = 1 | (3 << 4) | (1 << 6) | (1 << 7) | (3 << 32);

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Run the system instruction `i` (SYSTEM, FENCE.I, AMOCAS.Q) at PC.
pub fn exec<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
    fx: &mut Vec<SysEffect>,
) -> Sys {
    match i & 0x7f {
        // FENCE.I: code may have changed
        0x0f => {
            fx.push(SysEffect::CodeChanged);
            return Sys::Next;
        }
        0x2f => return amocas_q(st, mem, i),
        _ => {}
    }
    let f3 = bits(i, 14, 12);
    let rd = bits(i, 11, 7);
    let rs1 = bits(i, 19, 15);
    if f3 != 0 && f3 != 4 {
        return csr_insn(st, mem, i, fx);
    }
    if f3 == 4 {
        // Zimop: MOP.R.n, MOP.RR.n write 0
        let mop = bits(i, 31, 31) == 1
            && bits(i, 29, 28) == 0
            && (bits(i, 25, 25) == 1 || bits(i, 25, 22) == 0b0111);
        if mop {
            if rd != 0 {
                st.x[rd as usize] = 0;
            }
            return Sys::Next;
        }
        // (the hypervisor's loads and stores: not here)
        return Sys::Illegal;
    }
    let user = st.level == level::U;
    match i {
        // ECALL
        0x0000_0073 => {
            if user {
                return Sys::Raise(Exception {
                    cause: cause::ECALL_U,
                    tval: 0,
                });
            }
            let mut a = [0u64; 8];
            a.copy_from_slice(&st.x[10..18]);
            let outcome = mem.platform().sbi(&mut a);
            st.x[10] = a[0];
            st.x[11] = a[1];
            match outcome {
                CallOutcome::Done => Sys::Next,
                CallOutcome::Off => Sys::Off,
                CallOutcome::Wait => Sys::Wait,
                CallOutcome::RemoteFence => {
                    fx.push(SysEffect::RemoteTlbFlush);
                    Sys::Next
                }
            }
        }
        // EBREAK
        0x0010_0073 => Sys::Raise(Exception {
            cause: cause::BREAKPOINT,
            tval: st.pc,
        }),
        // SRET
        0x1020_0073 => {
            if user {
                return Sys::Illegal;
            }
            let s = st.csr.sstatus;
            st.level = if s & sstatus::SPP != 0 {
                level::S
            } else {
                level::U
            };
            let mut n = s & !(sstatus::SIE | sstatus::SPP);
            if s & sstatus::SPIE != 0 {
                n |= sstatus::SIE;
            }
            n |= sstatus::SPIE;
            st.csr.sstatus = n;
            st.pc = st.csr.sepc;
            fx.push(SysEffect::ModeChanged);
            fx.push(SysEffect::InterruptWindow);
            Sys::Return
        }
        // WFI
        0x1050_0073 => {
            if user {
                return Sys::Illegal;
            }
            Sys::Wait
        }
        // Zawrs: WRS.NTO, WRS.STO (a wait that may end at once)
        0x00d0_0073 | 0x01d0_0073 => Sys::Next,
        _ => {
            let f7 = bits(i, 31, 25);
            let rs2 = bits(i, 24, 20);
            if rd != 0 {
                return Sys::Illegal;
            }
            match f7 {
                // SFENCE.VMA, SINVAL.VMA
                0b0001001 | 0b0001011 => {
                    if user {
                        return Sys::Illegal;
                    }
                    fx.push(if rs1 != 0 {
                        SysEffect::TlbFlushPage(st.x[rs1 as usize])
                    } else if rs2 != 0 {
                        SysEffect::TlbFlushAsid(st.x[rs2 as usize] as u16)
                    } else {
                        SysEffect::TlbFlushAll
                    });
                    Sys::Next
                }
                // SFENCE.W.INVAL, SFENCE.INVAL.IR: the order of the invalidations, which take effect at once here
                0b0001100 if rs1 == 0 && (rs2 == 0 || rs2 == 1) => {
                    if user {
                        return Sys::Illegal;
                    }
                    Sys::Next
                }
                _ => Sys::Illegal,
            }
        }
    }
}

/// AMOCAS.Q (Zacas): a 128-bit compare-and-swap on the register pairs rd, rd+1 (expected, and the old value's
/// destination) and rs2, rs2+1 (the new value).
fn amocas_q<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, i: u32) -> Sys {
    let (rd, rs1, rs2) = (
        bits(i, 11, 7) as usize,
        bits(i, 19, 15) as usize,
        bits(i, 24, 20) as usize,
    );
    if rd & 1 != 0 || rs2 & 1 != 0 {
        return Sys::Illegal;
    }
    let pair = |st: &ArchState, r: usize| -> u128 {
        if r == 0 {
            0
        } else {
            st.x[r] as u128 | (st.x[r + 1] as u128) << 64
        }
    };
    let addr = st.x[rs1];
    if addr & 15 != 0 {
        return Sys::Raise(Exception {
            cause: cause::STORE_MISALIGNED,
            tval: addr,
        });
    }
    let (expected, new) = (pair(st, rd), pair(st, rs2));
    let v = match mem.cas16(st, addr, expected, new) {
        Ok(v) => v,
        Err(f) => return Sys::Raise(Exception::from_fault(as_store(f))),
    };
    if rd != 0 {
        st.x[rd] = v as u64;
        st.x[rd + 1] = (v >> 64) as u64;
    }
    Sys::Next
}

/// The CSR instructions: CSRRW, CSRRS, CSRRC and their immediate forms.
fn csr_insn<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    i: u32,
    fx: &mut Vec<SysEffect>,
) -> Sys {
    let f3 = bits(i, 14, 12);
    let rd = bits(i, 11, 7) as usize;
    let rs1 = bits(i, 19, 15);
    let num = (i >> 20) as u16;
    let src = if f3 >= 5 {
        rs1 as u64
    } else {
        st.x[rs1 as usize]
    };
    let op = f3 & 3;
    // CSRRS and CSRRC with x0 (or a zero immediate) write nothing; CSRRW with rd x0 reads nothing
    let writes = op == 1 || rs1 != 0;
    let reads = op != 1 || rd != 0;
    // the CSR's level (bits 9..8) and whether it is read only (bits 11..10 both set)
    let needs = (num >> 8) & 3;
    if needs > st.level as u16 || (writes && num >> 10 == 3) {
        return Sys::Illegal;
    }
    let old = if reads || op != 1 {
        match read(st, mem, num) {
            Some(v) => v,
            None => return Sys::Illegal,
        }
    } else {
        0
    };
    if writes {
        let new = match op {
            1 => src,
            2 => old | src,
            _ => old & !src,
        };
        if write(st, mem, num, new, fx).is_none() {
            return Sys::Illegal;
        }
    }
    if rd != 0 {
        st.x[rd] = old;
    }
    Sys::Next
}

/// The value of CSR `num` as the processor reads it now; `None`: there is no such CSR, or it may not be read now.
pub fn read<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M, num: u16) -> Option<u64> {
    use csr::*;
    let fp = st.fs() != sstatus::OFF;
    let vec = st.vs() != sstatus::OFF;
    Some(match num {
        FFLAGS if fp => (st.fcsr & 0x1f) as u64,
        FRM if fp => ((st.fcsr >> 5) & 7) as u64,
        FCSR if fp => (st.fcsr & 0xff) as u64,
        VSTART if vec => st.vstart,
        VXSAT if vec => (st.vcsr & 1) as u64,
        VXRM if vec => ((st.vcsr >> 1) & 3) as u64,
        VCSR if vec => (st.vcsr & 7) as u64,
        VL if vec => st.vl,
        VTYPE if vec => st.vtype,
        VLENB if vec => VLEN_BYTES,
        CYCLE..=HPMCOUNTER31 => {
            // (U-mode reads the counters scounteren allows)
            if st.level == level::U && st.csr.scounteren >> (num - CYCLE) & 1 == 0 {
                return None;
            }
            match num {
                // (cycles and instructions retired are not counted: they read as the time, which goes on as they
                // would)
                CYCLE | TIME | INSTRET => mem.platform().csr_read(mcsr::TIME)?,
                _ => 0,
            }
        }
        SSTATUS => st.sstatus(),
        SIE => st.csr.sie,
        STVEC => st.csr.stvec,
        SCOUNTEREN => st.csr.scounteren as u64,
        SENVCFG => st.csr.senvcfg,
        SSCRATCH => st.csr.sscratch,
        SEPC => st.csr.sepc,
        SCAUSE => st.csr.scause,
        STVAL => st.csr.stval,
        SIP => {
            let lines = mem.platform().interrupts();
            st.csr.sip |= lines & (1 << irq::SSI);
            st.csr.sip | (lines & ((1 << irq::SEI) | (1 << irq::STI)))
        }
        STIMECMP => mem.platform().csr_read(mcsr::STIMECMP)?,
        SATP => st.csr.satp,
        SCOUNTOVF => 0,
        _ => return None,
    })
}

/// Write CSR `num`; `None`: there is no such CSR, or it may not be written now.
pub fn write<M: Memory + ?Sized>(
    st: &mut ArchState,
    mem: &mut M,
    num: u16,
    v: u64,
    fx: &mut Vec<SysEffect>,
) -> Option<()> {
    use csr::*;
    let fp = st.fs() != sstatus::OFF;
    let vec = st.vs() != sstatus::OFF;
    match num {
        FFLAGS if fp => {
            st.fcsr = (st.fcsr & !0x1f) | (v as u32 & 0x1f);
            st.fs_dirty();
        }
        FRM if fp => {
            st.fcsr = (st.fcsr & !0xe0) | ((v as u32 & 7) << 5);
            st.fs_dirty();
        }
        FCSR if fp => {
            st.fcsr = v as u32 & 0xff;
            st.fs_dirty();
        }
        VSTART if vec => {
            st.vstart = v & (VLEN_BYTES * 8 - 1);
            st.vs_dirty();
        }
        VXSAT if vec => {
            st.vcsr = (st.vcsr & !1) | (v as u32 & 1);
            st.vs_dirty();
        }
        VXRM if vec => {
            st.vcsr = (st.vcsr & !6) | ((v as u32 & 3) << 1);
            st.vs_dirty();
        }
        VCSR if vec => {
            st.vcsr = v as u32 & 7;
            st.vs_dirty();
        }
        SSTATUS => {
            let old = st.csr.sstatus;
            st.csr.sstatus = v & sstatus::WRITABLE;
            let changed = old ^ st.csr.sstatus;
            if changed & (sstatus::SUM | sstatus::MXR) != 0 {
                fx.push(SysEffect::AccessChanged);
            }
            if changed & (sstatus::FS | sstatus::VS) != 0 {
                fx.push(SysEffect::ModeChanged);
            }
            // (clearing SIE lets nothing through: only setting it may)
            if changed & st.csr.sstatus & sstatus::SIE != 0 {
                fx.push(SysEffect::InterruptWindow);
            }
        }
        SIE => {
            st.csr.sie = v & irq::MASK;
            mem.platform().enabled(st.csr.sie);
            fx.push(SysEffect::InterruptWindow);
        }
        STVEC => {
            // (the reserved modes are not taken)
            if v & 3 < 2 {
                st.csr.stvec = v;
            }
        }
        SCOUNTEREN => st.csr.scounteren = v as u32,
        SENVCFG => {
            let mut n = v & SENVCFG_WRITABLE;
            // CBIE 10 is reserved; PMM 01 is reserved (PMLEN 7 is 10, PMLEN 16 is 11)
            if (n >> 4) & 3 == 2 {
                n &= !(3 << 4);
            }
            if (n >> 32) & 3 == 1 {
                n &= !(3 << 32);
            }
            if n != st.csr.senvcfg {
                fx.push(SysEffect::ModeChanged);
            }
            st.csr.senvcfg = n;
        }
        SSCRATCH => st.csr.sscratch = v,
        SEPC => st.csr.sepc = v & !1,
        SCAUSE => st.csr.scause = v,
        STVAL => st.csr.stval = v,
        SIP => {
            st.csr.sip = v & irq::SOFT;
            fx.push(SysEffect::InterruptWindow);
        }
        STIMECMP => {
            mem.platform().csr_write(mcsr::STIMECMP, v)?;
            fx.push(SysEffect::InterruptWindow);
        }
        SATP => {
            // (a mode the processor does not have leaves satp as it is)
            let mode = v >> 60;
            if mode != 0 && crate::mmu::levels(mode).is_none() {
                return Some(());
            }
            let old = st.csr.satp;
            st.csr.satp = v;
            fx.push(if old >> 60 != v >> 60 {
                SysEffect::TranslationChanged
            } else {
                SysEffect::AddressSpaceChanged
            });
        }
        _ => return None,
    }
    Some(())
}

/// What a look at the interrupts found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupts {
    /// waiting (WFI) and nothing pending and enabled
    Wait,
    /// an interrupt was taken: execution goes on at its vector
    Taken,
    /// go on
    Run,
}

/// The interrupts pending and enabled in `sie`, as bits of `sip` (the machine's lines with the software bits).
pub fn pending<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M) -> u64 {
    pending_on(st, mem.platform())
}

/// [`pending`], asking the machine itself.
pub fn pending_on(st: &mut ArchState, machine: &mut dyn crate::Platform) -> u64 {
    let lines = machine.interrupts();
    st.csr.sip |= lines & (1 << irq::SSI);
    let sip = st.csr.sip | (lines & ((1 << irq::SEI) | (1 << irq::STI)));
    sip & st.csr.sie
}

/// Take an interrupt if one is pending, enabled and allowed (any at U-mode; at S-mode with `sstatus.SIE`); a waiting
/// processor wakes when one is pending and enabled in `sie` (whatever SIE says).
pub fn interrupts<M: Memory + ?Sized>(st: &mut ArchState, mem: &mut M) -> Interrupts {
    let p = pending(st, mem);
    if st.activity == Activity::WaitForInterrupt {
        if p == 0 {
            return Interrupts::Wait;
        }
        st.activity = Activity::Running;
    }
    if p == 0 || (st.level == level::S && st.csr.sstatus & sstatus::SIE == 0) {
        return Interrupts::Run;
    }
    // (the priority: external, software, timer, counter overflow)
    let n = [irq::SEI, irq::SSI, irq::STI, irq::LCOFI]
        .into_iter()
        .find(|n| p >> n & 1 != 0)
        .unwrap_or(irq::SEI);
    let pc = st.pc;
    exc::take(st, INTERRUPT | n as u64, 0, pc);
    Interrupts::Taken
}
