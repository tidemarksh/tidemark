//! The architectural state of one x86-64 logical processor.
//!
//! This is the only form in which CPU state crosses the boundary of an execution engine. It holds what the guest
//! can observe and nothing else: no call depth, no attention flags, no counters, no lazily evaluated flags. An engine
//! keeps guest state wherever it likes (wasm locals, its own memory) and fills this structure only at the observation
//! points (delivery of an exception or interrupt, a privileged instruction, a debug stop, a stopped vCPU).

use crate::x87::Fpu;

/// A segment register: the selector and the cached descriptor.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Segment {
    pub selector: u16,
    /// Descriptor bytes 5 and 6: type, S, DPL, P in the low byte; AVL, L, D/B, G in bits 12..16.
    pub attr: u16,
    pub limit: u32,
    pub base: u64,
}

/// GDTR or IDTR.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DescriptorTable {
    pub base: u64,
    pub limit: u16,
}

/// Indices into [`ArchState::gpr`], in instruction-encoding order.
pub mod gpr {
    pub const RAX: usize = 0;
    pub const RCX: usize = 1;
    pub const RDX: usize = 2;
    pub const RBX: usize = 3;
    pub const RSP: usize = 4;
    pub const RBP: usize = 5;
    pub const RSI: usize = 6;
    pub const RDI: usize = 7;
    pub const R11: usize = 11;
}

/// Indices into [`ArchState::seg`], in instruction-encoding order.
pub mod seg {
    pub const ES: usize = 0;
    pub const CS: usize = 1;
    pub const SS: usize = 2;
    pub const DS: usize = 3;
    pub const FS: usize = 4;
    pub const GS: usize = 5;
}

/// RFLAGS bits.
pub mod rflags {
    pub const CF: u64 = 1 << 0;
    pub const PF: u64 = 1 << 2;
    pub const AF: u64 = 1 << 4;
    pub const ZF: u64 = 1 << 6;
    pub const SF: u64 = 1 << 7;
    pub const TF: u64 = 1 << 8;
    pub const IF: u64 = 1 << 9;
    pub const DF: u64 = 1 << 10;
    pub const OF: u64 = 1 << 11;
    pub const IOPL: u64 = 3 << 12;
    pub const NT: u64 = 1 << 14;
    pub const RF: u64 = 1 << 16;
    pub const VM: u64 = 1 << 17;
    pub const AC: u64 = 1 << 18;
    pub const ID: u64 = 1 << 21;
    /// Bit 1 always reads as 1.
    pub const FIXED: u64 = 1 << 1;
    /// The six arithmetic flags.
    pub const ARITH: u64 = CF | PF | AF | ZF | SF | OF;
}

pub mod cr0 {
    pub const PE: u64 = 1 << 0;
    pub const MP: u64 = 1 << 1;
    pub const EM: u64 = 1 << 2;
    pub const TS: u64 = 1 << 3;
    pub const ET: u64 = 1 << 4;
    pub const NE: u64 = 1 << 5;
    pub const WP: u64 = 1 << 16;
    pub const AM: u64 = 1 << 18;
    pub const NW: u64 = 1 << 29;
    pub const CD: u64 = 1 << 30;
    pub const PG: u64 = 1 << 31;
}
pub mod cr4 {
    pub const VME: u64 = 1 << 0;
    pub const PVI: u64 = 1 << 1;
    pub const TSD: u64 = 1 << 2;
    pub const DE: u64 = 1 << 3;
    pub const PSE: u64 = 1 << 4;
    pub const PAE: u64 = 1 << 5;
    pub const MCE: u64 = 1 << 6;
    pub const PGE: u64 = 1 << 7;
    pub const PCE: u64 = 1 << 8;
    pub const OSFXSR: u64 = 1 << 9;
    pub const OSXMMEXCPT: u64 = 1 << 10;
    /// bits the model allows (no UMIP, LA57, VMX, SMX, FSGSBASE, PCIDE, OSXSAVE, SMEP, SMAP, PKE, CET)
    pub const ALLOWED: u64 =
        VME | PVI | TSD | DE | PSE | PAE | MCE | PGE | PCE | OSFXSR | OSXMMEXCPT;
}
pub mod efer {
    pub const SCE: u64 = 1 << 0;
    pub const LME: u64 = 1 << 8;
    pub const LMA: u64 = 1 << 10;
    pub const NXE: u64 = 1 << 11;
}

/// System registers reached through MOV CR, MSR access and the descriptor-table instructions.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SystemState {
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub xcr0: u64,
    pub gdtr: DescriptorTable,
    pub idtr: DescriptorTable,
    pub ldtr: Segment,
    pub tr: Segment,
    /// DR0..DR7 (DR4 and DR5 alias DR6 and DR7)
    pub dr: [u64; 8],
    // MSRs that are CPU state (the machine owns the others: APIC base, TSC deadline, ...).
    pub star: u64,
    pub lstar: u64,
    pub cstar: u64,
    pub sfmask: u64,
    pub kernel_gs_base: u64,
    pub sysenter_cs: u64,
    pub sysenter_esp: u64,
    pub sysenter_eip: u64,
    pub pat: u64,
    pub tsc_aux: u64,
    pub spec_ctrl: u64,
    pub misc_enable: u64,
    pub ucode_rev: u64,
    pub debugctl: u64,
    /// The guest's TSC is the machine's TSC plus this (IA32_TSC and IA32_TSC_ADJUST move it).
    pub tsc_offset: u64,
    pub tsc_adjust: u64,
}

impl Default for SystemState {
    fn default() -> Self {
        // State after RESET (SDM Vol. 3A, table 10-1).
        SystemState {
            cr0: 0x6000_0010,
            cr2: 0,
            cr3: 0,
            cr4: 0,
            efer: 0,
            xcr0: 1,
            gdtr: DescriptorTable {
                base: 0,
                limit: 0xffff,
            },
            idtr: DescriptorTable {
                base: 0,
                limit: 0xffff,
            },
            ldtr: Segment {
                selector: 0,
                attr: 0x0082,
                limit: 0xffff,
                base: 0,
            },
            tr: Segment {
                selector: 0,
                attr: 0x008b,
                limit: 0xffff,
                base: 0,
            },
            dr: [0, 0, 0, 0, 0, 0, 0xffff_0ff0, 0x400],
            star: 0,
            lstar: 0,
            cstar: 0,
            sfmask: 0,
            kernel_gs_base: 0,
            sysenter_cs: 0,
            sysenter_esp: 0,
            sysenter_eip: 0,
            pat: 0x0007_0406_0007_0406,
            tsc_aux: 0,
            spec_ctrl: 0,
            // fast strings; BTS and PEBS unavailable
            misc_enable: 1 | (1 << 11) | (1 << 12),
            ucode_rev: 1 << 32,
            debugctl: 0,
            tsc_offset: 0,
            tsc_adjust: 0,
        }
    }
}

/// Why the processor is not executing instructions.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Activity {
    #[default]
    Running,
    /// After HLT: resumes at an interrupt, NMI, INIT or reset.
    Halted,
    /// An application processor that has not received its startup IPI yet.
    WaitForSipi,
    /// After a triple fault.
    Shutdown,
}

/// Everything about one logical processor that the guest can observe.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ArchState {
    pub gpr: [u64; 16],
    pub rip: u64,
    /// All of RFLAGS, materialized.
    pub rflags: u64,
    pub seg: [Segment; 6],
    pub sys: SystemState,
    /// x87, MMX, XMM0..15 and MXCSR.
    pub fpu: Fpu,
    pub activity: Activity,
    /// Interrupts are held off until after the next instruction (after STI or MOV SS / POP SS).
    pub interrupt_shadow: bool,
}

impl Default for ArchState {
    /// The state after RESET.
    fn default() -> Self {
        let data = Segment {
            selector: 0,
            attr: 0x0093,
            limit: 0xffff,
            base: 0,
        };
        let mut seg = [data; 6];
        seg[seg::CS] = Segment {
            selector: 0xf000,
            attr: 0x009b,
            limit: 0xffff,
            base: 0xffff_0000,
        };
        let mut gpr = [0u64; 16];
        gpr[gpr::RDX] = 0x0000_0600;
        ArchState {
            gpr,
            rip: 0xfff0,
            rflags: rflags::FIXED,
            seg,
            sys: SystemState::default(),
            fpu: Fpu::default(),
            activity: Activity::Running,
            interrupt_shadow: false,
        }
    }
}

impl ArchState {
    /// Current privilege level (SS.DPL).
    pub fn cpl(&self) -> u8 {
        ((self.seg[seg::SS].attr >> 5) & 3) as u8
    }

    /// Set the privilege level (the DPL of the cached SS descriptor), as a control transfer does.
    pub fn set_cpl(&mut self, cpl: u8) {
        let ss = &mut self.seg[seg::SS];
        ss.attr = (ss.attr & !(3 << 5)) | (((cpl & 3) as u16) << 5);
    }

    /// The arithmetic flags (CF PF AF ZF SF OF).
    pub fn arith_flags(&self) -> u64 {
        self.rflags & rflags::ARITH
    }

    /// Write RFLAGS: reserved bits read as 0, bit 1 as 1.
    pub fn set_rflags(&mut self, v: u64) {
        self.rflags = (v & 0x003f_7fd5) | rflags::FIXED;
    }

    /// 64-bit code is running (IA-32e mode active and CS.L set).
    pub fn long_mode_code(&self) -> bool {
        self.sys.efer & (1 << 10) != 0 && self.seg[seg::CS].attr & (1 << 13) != 0
    }

    /// The state after an INIT (SDM Vol. 3A, table 10-1): as after RESET, except the x87, SSE and AVX state and the
    /// MSRs, which INIT leaves as they were (EFER aside, which INIT clears). The processor then waits for a startup
    /// IPI.
    pub fn after_init(&self) -> ArchState {
        let mut s = ArchState::default();
        s.fpu = self.fpu.clone();
        let (o, n) = (&self.sys, &mut s.sys);
        n.star = o.star;
        n.lstar = o.lstar;
        n.cstar = o.cstar;
        n.sfmask = o.sfmask;
        n.kernel_gs_base = o.kernel_gs_base;
        n.sysenter_cs = o.sysenter_cs;
        n.sysenter_esp = o.sysenter_esp;
        n.sysenter_eip = o.sysenter_eip;
        n.pat = o.pat;
        n.tsc_aux = o.tsc_aux;
        n.spec_ctrl = o.spec_ctrl;
        n.misc_enable = o.misc_enable;
        n.ucode_rev = o.ucode_rev;
        n.debugctl = o.debugctl;
        n.tsc_offset = o.tsc_offset;
        n.tsc_adjust = o.tsc_adjust;
        s.activity = Activity::WaitForSipi;
        s
    }

    /// A startup IPI with `vector`: a processor waiting for one starts in real mode at `vector` x 4096.
    pub fn start_at(&mut self, vector: u8) {
        let cs = &mut self.seg[seg::CS];
        cs.selector = (vector as u16) << 8;
        cs.base = (vector as u64) << 12;
        cs.limit = 0xffff;
        cs.attr = 0x009b;
        self.rip = 0;
        self.activity = Activity::Running;
    }

    /// Real mode (CR0.PE clear).
    pub fn real_mode(&self) -> bool {
        self.sys.cr0 & cr0::PE == 0
    }

    /// The default operand and address size of the code running now, in bits: 64, else CS.D (32 or 16).
    pub fn code_bits(&self) -> u32 {
        if self.long_mode_code() {
            64
        } else if self.seg[seg::CS].attr & (1 << 14) != 0 {
            32
        } else {
            16
        }
    }

    /// The size of the stack pointer, in bits: 64 in 64-bit code, else SS.B (32 or 16).
    pub fn stack_bits(&self) -> u32 {
        if self.long_mode_code() {
            64
        } else if self.seg[seg::SS].attr & (1 << 14) != 0 {
            32
        } else {
            16
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_state() {
        let s = ArchState::default();
        assert_eq!(s.rip, 0xfff0);
        assert_eq!(s.seg[seg::CS].base, 0xffff_0000);
        assert_eq!(s.rflags, 2);
        assert_eq!(s.cpl(), 0);
        assert!(!s.long_mode_code());
        assert_eq!(s.sys.cr0, 0x6000_0010);
    }

    #[test]
    fn cpl_follows_ss_dpl() {
        let mut s = ArchState::default();
        s.seg[seg::SS].attr = 0x00f3;
        assert_eq!(s.cpl(), 3);
        s.set_cpl(0);
        assert_eq!((s.cpl(), s.seg[seg::SS].attr), (0, 0x0093));
    }

    #[test]
    fn the_state_crosses_as_bytes_that_fit_their_place() {
        use tm_engine_api::shared;
        let mut s = ArchState::default();
        s.gpr[gpr::RAX] = 0x1122_3344_5566_7788;
        s.rip = 0xffff_ffff_8100_0000;
        s.seg[seg::FS].base = 0x7f00_1234_0000;
        s.sys.efer = 0xd01;
        s.fpu.xmm[15] = [1, u64::MAX];
        s.activity = Activity::Halted;
        s.interrupt_shadow = true;
        let bytes = shared::state_bytes(&s);
        assert!(
            bytes.len() as u64 <= shared::STATE_MOST,
            "{} bytes",
            bytes.len()
        );
        assert_eq!(shared::state_from::<ArchState>(&bytes), Some(s));
        assert_eq!(
            shared::state_from::<ArchState>(&bytes[..bytes.len() - 1]),
            None
        );
    }
}
