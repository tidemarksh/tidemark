//! The supervisor's execution environment: SBI (the RISC-V Supervisor Binary Interface, version 2.0) answered by the
//! machine, as KVM answers it for QEMU's virt (and as AArch64's machine answers PSCI). BASE, TIME, IPI, RFENCE, HSM,
//! SRST, PMU and DBCN, and the legacy console and shutdown calls.

use tm_cpu_riscv64::ArchState;
use tm_cpu_riscv64::arch::level;
use tm_cpu_riscv64::platform::CallOutcome;

use super::*;

/// Extension IDs.
mod ext {
    pub const LEGACY_SET_TIMER: u64 = 0x00;
    pub const LEGACY_PUTCHAR: u64 = 0x01;
    pub const LEGACY_GETCHAR: u64 = 0x02;
    pub const LEGACY_SHUTDOWN: u64 = 0x08;
    pub const BASE: u64 = 0x10;
    pub const TIME: u64 = 0x5449_4d45;
    pub const IPI: u64 = 0x73_5049;
    pub const RFENCE: u64 = 0x5246_4e43;
    pub const HSM: u64 = 0x48_534d;
    pub const SRST: u64 = 0x5352_5354;
    pub const PMU: u64 = 0x50_4d55;
    pub const DBCN: u64 = 0x4442_434e;
}

/// Error codes.
const SUCCESS: i64 = 0;
const NOT_SUPPORTED: i64 = -2;
const INVALID_PARAM: i64 = -3;
const ALREADY_AVAILABLE: i64 = -6;

/// The implementation ID BASE reports (not one of the registered ones: this machine's).
const IMPL_ID: u64 = 0x746d;

fn supported(eid: u64) -> bool {
    use ext::*;
    matches!(
        eid,
        LEGACY_SET_TIMER
            | LEGACY_PUTCHAR
            | LEGACY_GETCHAR
            | LEGACY_SHUTDOWN
            | BASE
            | TIME
            | IPI
            | RFENCE
            | HSM
            | SRST
            | PMU
            | DBCN
    )
}

impl Virt {
    /// An SBI call from hart `k`'s S-mode: a0..a7 in `a` (a7 the extension, a6 the function), the error and value
    /// into a0 and a1.
    pub fn sbi(&mut self, k: usize, a: &mut [u64; 8]) -> CallOutcome {
        let (eid, fid) = (a[7], a[6]);
        let mut outcome = CallOutcome::Done;
        let (error, value): (i64, u64) = match eid {
            // the legacy calls answer in a0 only
            ext::LEGACY_SET_TIMER => {
                self.harts[k].stimecmp = a[0];
                a[0] = 0;
                return CallOutcome::Done;
            }
            ext::LEGACY_PUTCHAR => {
                self.uart.out.push(a[0] as u8);
                a[0] = 0;
                return CallOutcome::Done;
            }
            ext::LEGACY_GETCHAR => {
                a[0] = -1i64 as u64;
                return CallOutcome::Done;
            }
            ext::LEGACY_SHUTDOWN => {
                self.power = Some(PowerRequest::Off);
                return CallOutcome::Done;
            }
            ext::BASE => match fid {
                // the specification's version: 2.0
                0 => (SUCCESS, 0x0200_0000),
                1 => (SUCCESS, IMPL_ID),
                2 => (SUCCESS, 1),
                3 => (SUCCESS, supported(a[0]) as u64),
                // mvendorid, marchid, mimpid
                4..=6 => (SUCCESS, 0),
                _ => (NOT_SUPPORTED, 0),
            },
            ext::TIME => match fid {
                0 => {
                    self.harts[k].stimecmp = a[0];
                    (SUCCESS, 0)
                }
                _ => (NOT_SUPPORTED, 0),
            },
            ext::IPI => match fid {
                0 => match self.harts_of(a[0], a[1]) {
                    Some(mask) => {
                        for j in 0..self.harts.len() {
                            if mask >> j & 1 != 0 {
                                self.harts[j].ipi = true;
                                self.woken |= 1 << j;
                            }
                        }
                        (SUCCESS, 0)
                    }
                    None => (INVALID_PARAM, 0),
                },
                _ => (NOT_SUPPORTED, 0),
            },
            ext::RFENCE => match fid {
                // (FENCE.I on other harts: the engine finds written code by itself)
                0 => (SUCCESS, 0),
                // SFENCE.VMA, with or without an ASID, on other harts
                1 | 2 => match self.harts_of(a[0], a[1]) {
                    Some(_) => {
                        outcome = CallOutcome::RemoteFence;
                        (SUCCESS, 0)
                    }
                    None => (INVALID_PARAM, 0),
                },
                _ => (NOT_SUPPORTED, 0),
            },
            ext::HSM => match fid {
                // HART_START
                0 => match self.hart_index(a[0]) {
                    None => (INVALID_PARAM, 0),
                    Some(j) if self.harts[j].power != HartPower::Off => (ALREADY_AVAILABLE, 0),
                    Some(j) => {
                        self.harts[j].power = HartPower::Starting {
                            entry: a[1],
                            opaque: a[2],
                        };
                        self.woken |= 1 << j;
                        (SUCCESS, 0)
                    }
                },
                // HART_STOP
                1 => {
                    self.harts[k].power = HartPower::Off;
                    return CallOutcome::Off;
                }
                // HART_GET_STATUS: started, stopped, start pending
                2 => match self.hart_index(a[0]) {
                    None => (INVALID_PARAM, 0),
                    Some(j) => (
                        SUCCESS,
                        match self.harts[j].power {
                            HartPower::On => 0,
                            HartPower::Off => 1,
                            HartPower::Starting { .. } => 2,
                        },
                    ),
                },
                // HART_SUSPEND: the retentive kind is a wait for an interrupt (the device tree offers no other)
                3 if a[0] as u32 == 0 => {
                    outcome = CallOutcome::Wait;
                    (SUCCESS, 0)
                }
                3 => (NOT_SUPPORTED, 0),
                _ => (NOT_SUPPORTED, 0),
            },
            ext::SRST => match fid {
                0 => match a[0] as u32 {
                    0 => {
                        self.power = Some(PowerRequest::Off);
                        (SUCCESS, 0)
                    }
                    1 | 2 => {
                        self.power = Some(PowerRequest::Reset);
                        (SUCCESS, 0)
                    }
                    _ => (INVALID_PARAM, 0),
                },
                _ => (NOT_SUPPORTED, 0),
            },
            // The counters: cycle, time and instret (hardware counters 0..2, their CSRs 0xc00..0xc02, 64 bits), which
            // count the time; no firmware counters. (Linux gives U-mode the time, `scounteren.TM`, only once it found
            // this extension: without it Debian's systemd-udevd took an illegal instruction at its first `rdtime`.)
            ext::PMU => match fid {
                // NUM_COUNTERS
                0 => (SUCCESS, 3),
                // COUNTER_GET_INFO: the CSR, the width less one, a hardware counter
                1 if a[0] < 3 => (SUCCESS, (0xc00 + a[0]) | (63 << 12)),
                1 => (INVALID_PARAM, 0),
                // COUNTER_CONFIG_MATCHING: the general hardware events CPU_CYCLES and INSTRUCTIONS
                2 => {
                    let (base, mask, event) = (a[0], a[1], a[3] as u32);
                    let want = match (event >> 16, event & 0xffff) {
                        (0, 1) => Some(0),
                        (0, 2) => Some(2),
                        _ => None,
                    };
                    match want {
                        Some(c) if c >= base && (mask >> (c - base)) & 1 != 0 => (SUCCESS, c),
                        Some(_) => (INVALID_PARAM, 0),
                        None => (NOT_SUPPORTED, 0),
                    }
                }
                // COUNTER_START, COUNTER_STOP (the counters always count)
                3 | 4 => (SUCCESS, 0),
                _ => (NOT_SUPPORTED, 0),
            },
            ext::DBCN => match fid {
                // CONSOLE_WRITE: bytes in guest memory, to the terminal
                0 => {
                    let n = a[0].min(4096) as usize;
                    let at = a[1] | a[2] << 32;
                    let mut b = vec![0u8; n];
                    match self.mem.read(at, &mut b) {
                        Ok(()) => {
                            self.uart.out.extend_from_slice(&b);
                            (SUCCESS, n as u64)
                        }
                        Err(_) => (INVALID_PARAM, 0),
                    }
                }
                // CONSOLE_READ: the terminal's keys go to the serial port
                1 => (SUCCESS, 0),
                // CONSOLE_WRITE_BYTE
                2 => {
                    self.uart.out.push(a[0] as u8);
                    (SUCCESS, 0)
                }
                _ => (NOT_SUPPORTED, 0),
            },
            _ => (NOT_SUPPORTED, 0),
        };
        a[0] = error as u64;
        a[1] = value;
        outcome
    }

    /// The hart with ID `id` (hart IDs are the harts' numbers).
    fn hart_index(&self, id: u64) -> Option<usize> {
        ((id as usize) < self.harts.len()).then_some(id as usize)
    }

    /// The harts a hart mask names (`mask` from hart `base`; a base of -1: every hart); none if it names one there is
    /// not.
    fn harts_of(&self, mask: u64, base: u64) -> Option<u64> {
        let all = u64::MAX >> (64 - self.harts.len());
        if base == u64::MAX {
            return Some(all);
        }
        if base >= self.harts.len() as u64 {
            return None;
        }
        let m = mask << base;
        // (a bit shifted out, or a bit of a hart beyond the last, names a hart there is not)
        if m >> base != mask || m & !all != 0 {
            return None;
        }
        Some(m)
    }

    /// The state a hart starts in after HSM's HART_START: S-mode, translation off, interrupts off, at `entry` with
    /// a0 = its ID and a1 = `opaque`.
    pub fn start_state(&self, k: usize, entry: u64, opaque: u64) -> ArchState {
        let mut st = ArchState {
            pc: entry,
            hartid: k as u64,
            level: level::S,
            ..ArchState::default()
        };
        st.x[10] = k as u64;
        st.x[11] = opaque;
        st
    }
}
