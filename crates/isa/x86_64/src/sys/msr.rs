//! Model-specific registers that are CPU state. The machine owns the APIC base and the TSC deadline (`Platform`).
//! Unknown MSRs raise #GP(0): Linux reads optional ones with `rdmsr_safe`.

use crate::arch::{ArchState, efer, seg};
use crate::platform::Platform;

/// IA32_ARCH_CAPABILITIES: RDCL_NO, IBRS_ALL, SKIP_VMENTRY_L1DFLUSH, SSB_NO, MDS_NO, PSCHANGE_MC_NO, TAA_NO,
/// SBDR_SSDP_NO, FBSDP_NO, PSDP_NO, BHI_NO, PBRSB_NO, GDS_NO, RFDS_NO, and bit 62 (ITS_NO in later kernels).
/// The machine's CPUID leaf 7 must offer the MSR.
pub const ARCH_CAPABILITIES: u64 = (1 << 0)
    | (1 << 1)
    | (1 << 3)
    | (1 << 4)
    | (1 << 5)
    | (1 << 6)
    | (1 << 8)
    | (1 << 13)
    | (1 << 14)
    | (1 << 15)
    | (1 << 20)
    | (1 << 24)
    | (1 << 26)
    | (1 << 27)
    | (1 << 62);

pub const TSC: u32 = 0x10;
pub const PLATFORM_ID: u32 = 0x17;
pub const APIC_BASE: u32 = 0x1b;
pub const FEATURE_CONTROL: u32 = 0x3a;
pub const TSC_ADJUST: u32 = 0x3b;
pub const SPEC_CTRL: u32 = 0x48;
pub const PRED_CMD: u32 = 0x49;
pub const UCODE_WRITE: u32 = 0x79;
pub const UCODE_REV: u32 = 0x8b;
pub const ARCH_CAP: u32 = 0x10a;
pub const FLUSH_CMD: u32 = 0x10b;
pub const SYSENTER_CS: u32 = 0x174;
pub const SYSENTER_ESP: u32 = 0x175;
pub const SYSENTER_EIP: u32 = 0x176;
pub const MISC_ENABLE: u32 = 0x1a0;
pub const DEBUGCTL: u32 = 0x1d9;
pub const PAT: u32 = 0x277;
pub const TSC_DEADLINE: u32 = 0x6e0;
pub const EFER: u32 = 0xc000_0080;
pub const STAR: u32 = 0xc000_0081;
pub const LSTAR: u32 = 0xc000_0082;
pub const CSTAR: u32 = 0xc000_0083;
pub const SFMASK: u32 = 0xc000_0084;
pub const FS_BASE: u32 = 0xc000_0100;
pub const GS_BASE: u32 = 0xc000_0101;
pub const KERNEL_GS_BASE: u32 = 0xc000_0102;
pub const TSC_AUX: u32 = 0xc000_0103;

pub use crate::paging::canonical;

/// the guest TSC
pub fn tsc(cpu: &ArchState, bus: &mut dyn Platform) -> u64 {
    bus.tsc().wrapping_add(cpu.sys.tsc_offset)
}

/// RDMSR: Err(()) = #GP(0)
pub fn read(cpu: &mut ArchState, bus: &mut dyn Platform, msr: u32) -> Result<u64, ()> {
    if let Some(v) = bus.msr_read(msr) {
        return Ok(v);
    }
    let s = &cpu.sys;
    Ok(match msr {
        TSC => return Ok(tsc(cpu, bus)),
        PLATFORM_ID => 0,
        FEATURE_CONTROL => 1, // locked, no VMX
        TSC_ADJUST => s.tsc_adjust,
        SPEC_CTRL => s.spec_ctrl,
        UCODE_REV => s.ucode_rev,
        ARCH_CAP => ARCH_CAPABILITIES,
        SYSENTER_CS => s.sysenter_cs,
        SYSENTER_ESP => s.sysenter_esp,
        SYSENTER_EIP => s.sysenter_eip,
        MISC_ENABLE => s.misc_enable,
        DEBUGCTL => s.debugctl,
        PAT => s.pat,
        EFER => s.efer,
        STAR => s.star,
        LSTAR => s.lstar,
        CSTAR => s.cstar,
        SFMASK => s.sfmask,
        FS_BASE => cpu.seg[seg::FS].base,
        GS_BASE => cpu.seg[seg::GS].base,
        KERNEL_GS_BASE => s.kernel_gs_base,
        TSC_AUX => s.tsc_aux,
        _ => return Err(()),
    })
}

/// What a WRMSR changed, for the caller (paging mode, nothing).
pub enum WrmsrEffect {
    None,
    /// EFER changed: the paging mode (NXE) and the TLBs must be updated
    Efer,
}

/// WRMSR: Err(()) = #GP(0)
pub fn write(
    cpu: &mut ArchState,
    bus: &mut dyn Platform,
    msr: u32,
    v: u64,
) -> Result<WrmsrEffect, ()> {
    if bus.msr_write(msr, v).is_some() {
        return Ok(WrmsrEffect::None);
    }
    let s = &mut cpu.sys;
    match msr {
        TSC => {
            let t = bus.tsc();
            let s = &mut cpu.sys;
            let old = s.tsc_offset;
            s.tsc_offset = v.wrapping_sub(t);
            s.tsc_adjust = s.tsc_adjust.wrapping_add(s.tsc_offset.wrapping_sub(old));
        }
        TSC_ADJUST => {
            let d = v.wrapping_sub(s.tsc_adjust);
            s.tsc_adjust = v;
            s.tsc_offset = s.tsc_offset.wrapping_add(d);
        }
        // IBRS, STIBP, SSBD, BHI_DIS_S
        SPEC_CTRL => {
            if v & !0x407 != 0 {
                return Err(());
            }
            s.spec_ctrl = v;
        }
        PRED_CMD | FLUSH_CMD => {}
        UCODE_WRITE => {}
        UCODE_REV => {}
        SYSENTER_CS => s.sysenter_cs = v & 0xffff,
        SYSENTER_ESP => {
            if !canonical(v) {
                return Err(());
            }
            s.sysenter_esp = v;
        }
        SYSENTER_EIP => {
            if !canonical(v) {
                return Err(());
            }
            s.sysenter_eip = v;
        }
        MISC_ENABLE => {
            // writable: fast strings (0); the rest keeps the model's value
            s.misc_enable = (s.misc_enable & !1) | (v & 1);
        }
        DEBUGCTL => s.debugctl = v & 0x3,
        PAT => {
            // each byte must be a valid memory type (0, 1, 4, 5, 6, 7)
            for k in 0..8 {
                let t = (v >> (8 * k)) & 0xff;
                if !matches!(t, 0 | 1 | 4 | 5 | 6 | 7) {
                    return Err(());
                }
            }
            s.pat = v;
        }
        EFER => {
            let allowed = efer::SCE | efer::LME | efer::LMA | efer::NXE;
            if v & !allowed != 0 {
                return Err(());
            }
            // LMA is read-only: it follows LME and CR0.PG
            let lma = s.efer & efer::LMA;
            s.efer = (v & !efer::LMA) | lma;
            return Ok(WrmsrEffect::Efer);
        }
        STAR => s.star = v,
        LSTAR => {
            if !canonical(v) {
                return Err(());
            }
            s.lstar = v;
        }
        CSTAR => {
            if !canonical(v) {
                return Err(());
            }
            s.cstar = v;
        }
        SFMASK => s.sfmask = v & 0xffff_ffff,
        FS_BASE => {
            if !canonical(v) {
                return Err(());
            }
            cpu.seg[seg::FS].base = v;
        }
        GS_BASE => {
            if !canonical(v) {
                return Err(());
            }
            cpu.seg[seg::GS].base = v;
        }
        KERNEL_GS_BASE => {
            if !canonical(v) {
                return Err(());
            }
            s.kernel_gs_base = v;
        }
        TSC_AUX => s.tsc_aux = v & 0xffff_ffff,
        _ => return Err(()),
    }
    Ok(WrmsrEffect::None)
}
