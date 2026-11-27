//! PSCI over HVC: processors turned on and off, the system powered off and reset.

use tm_cpu_aarch64::arch::{ArchState, daif};
use tm_cpu_aarch64::platform::CallOutcome;

use super::*;

/// A processor's power state, as PSCI sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CpuPower {
    On,
    Off,
    /// CPU_ON was called: it starts at `entry` with X0 = `context`
    Starting {
        entry: u64,
        context: u64,
    },
}

impl Virt {
    /// PSCI (DEN 0022) over HVC, for processor `k`.
    pub fn psci(&mut self, k: usize, x: &mut [u64; 31]) -> CallOutcome {
        const NOT_SUPPORTED: u64 = -1i64 as u64;
        const INVALID: u64 = -2i64 as u64;
        const ALREADY_ON: u64 = -4i64 as u64;
        let fid = x[0] as u32;
        let r = match fid {
            0x8400_0000 => 0x0001_0000,
            0x8400_0001 | 0xc400_0001 => 0,
            0x8400_0002 => {
                self.cpus[k] = CpuPower::Off;
                return CallOutcome::Off;
            }
            0x8400_0003 | 0xc400_0003 => {
                let target = self
                    .mpidr
                    .iter()
                    .position(|m| m & 0xff_00ff_ffff == x[1] & 0xff_00ff_ffff);
                match target {
                    None => INVALID,
                    Some(t) if self.cpus[t] != CpuPower::Off => ALREADY_ON,
                    Some(t) => {
                        self.cpus[t] = CpuPower::Starting {
                            entry: x[2],
                            context: x[3],
                        };
                        self.woken |= 1 << t;
                        0
                    }
                }
            }
            0x8400_0004 | 0xc400_0004 => {
                match self
                    .mpidr
                    .iter()
                    .position(|m| m & 0xff_00ff_ffff == x[1] & 0xff_00ff_ffff)
                {
                    None => INVALID,
                    Some(t) => match self.cpus[t] {
                        CpuPower::On => 0,
                        CpuPower::Off => 1,
                        CpuPower::Starting { .. } => 2,
                    },
                }
            }
            // MIGRATE_INFO_TYPE: no trusted OS
            0x8400_0006 => 2,
            0x8400_0008 => {
                self.power = Some(PowerRequest::Off);
                0
            }
            0x8400_0009 => {
                self.power = Some(PowerRequest::Reset);
                0
            }
            0x8400_000a => match x[1] as u32 {
                0x8400_0000 | 0x8400_0001 | 0xc400_0001 | 0x8400_0002 | 0x8400_0003
                | 0xc400_0003 | 0x8400_0004 | 0xc400_0004 | 0x8400_0006 | 0x8400_0008
                | 0x8400_0009 | 0x8400_000a => 0,
                _ => NOT_SUPPORTED,
            },
            _ => NOT_SUPPORTED,
        };
        x[0] = r;
        CallOutcome::Done
    }

    /// The state a processor starts in after PSCI's CPU_ON: EL1, MMU off, interrupts masked, at `entry` with X0 =
    /// `context`.
    pub fn start_state(&self, k: usize, entry: u64, context: u64) -> ArchState {
        let mut st = ArchState::default();
        st.sys.mpidr_el1 = self.mpidr[k];
        st.pc = entry;
        st.x[0] = context;
        st.pstate.daif = daif::D | daif::A | daif::I | daif::F;
        st
    }
}
