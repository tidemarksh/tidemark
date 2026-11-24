//! The machine's state for Suspend (as the pc's, `tm_platform_pc::pc::state`): every processor's architectural state
//! and power, every device's registers, the machine's time, as one self-describing document (CBOR, through serde).
//! Guest memory is not in it (the host saves the RAM and the firmware's code). What a device holds that is not state
//! (the signal to the disks' thread, a network card's wake, the fw_cfg items, the variable store's contents) is the
//! fresh machine's: a saved state is taken onto a machine built anew from the same configuration.

use serde::{Deserialize, Serialize};
use tm_devices::flash::Flash;
use tm_devices::fw_cfg::FwCfg;
use tm_isa_arm64::ArchState;

use crate::gic::Gic;
use crate::pci::{Function, Pcie};
use crate::{CpuPower, Timer, Virt};
use tm_devices::pl011::Pl011;
use tm_devices::pl031::Pl031;
use tm_devices::pl061::Pl061;

/// The version of the saved form: raised whenever a saved type changes, so an older state is refused instead of
/// read wrongly. (The arm64 machine's form; `arch` tells it from the pc's.)
pub const STATE_FORMAT: u32 = 1;

const ARCH: &str = "arm64";

#[derive(Serialize)]
struct Saving<'a> {
    format: u32,
    arch: &'static str,
    now: u64,
    /// per processor: its state, or none for one that is off (PSCI's CPU_ON starts it)
    cpus: &'a [Option<ArchState>],
    power: &'a [CpuPower],
    gic: &'a Gic,
    timers: &'a [Timer],
    uart: &'a Pl011,
    rtc: &'a Pl031,
    gpio: &'a Pl061,
    pci: &'a Pcie,
    fw_cfg: &'a FwCfg,
    flash: &'a Option<Flash>,
}

/// A saved state, read back.
#[derive(Deserialize)]
pub struct SavedState {
    pub format: u32,
    pub arch: String,
    /// the machine's time when it was saved (ns since it booted)
    pub now: u64,
    pub cpus: Vec<Option<ArchState>>,
    power: Vec<CpuPower>,
    gic: Gic,
    timers: Vec<Timer>,
    uart: Pl011,
    rtc: Pl031,
    gpio: Pl061,
    pci: Pcie,
    fw_cfg: FwCfg,
    flash: Option<Flash>,
}

impl SavedState {
    /// Read a saved state; why it cannot be used, if it cannot.
    pub fn decode(bytes: &[u8]) -> Result<SavedState, String> {
        #[derive(Deserialize)]
        struct Head {
            format: u32,
            #[serde(default)]
            arch: String,
        }
        let h: Head =
            ciborium::from_reader(bytes).map_err(|e| format!("not a saved machine state ({e})"))?;
        if h.arch != ARCH {
            return Err(format!(
                "saved by another kind of machine ({}), not an arm64 one",
                if h.arch.is_empty() { "x86-64" } else { &h.arch }
            ));
        }
        if h.format != STATE_FORMAT {
            return Err(format!(
                "saved by another version of Tidemark (state format {}, this one reads {STATE_FORMAT})",
                h.format
            ));
        }
        ciborium::from_reader(bytes).map_err(|e| format!("the saved state cannot be read ({e})"))
    }
}

impl Virt {
    /// The machine's state with its processors' (as `SavedState::decode` reads it back).
    pub fn save_state(&self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        let saving = Saving {
            format: STATE_FORMAT,
            arch: ARCH,
            now: self.now().saturating_sub(self.boot_ns),
            cpus,
            power: &self.cpus,
            gic: &self.gic,
            timers: &self.timers,
            uart: &self.uart,
            rtc: &self.rtc,
            gpio: &self.gpio,
            pci: &self.pci,
            fw_cfg: &self.fw_cfg,
            flash: &self.flash,
        };
        let mut out = Vec::new();
        ciborium::into_writer(&saving, &mut out).expect("a machine's state can be written");
        out
    }

    /// Take a saved state onto this machine, built anew from the same configuration and not run yet. The machine's
    /// time goes on from the saved one. Returns the processors' states, for their vCPUs (none: the processor is
    /// off); why not, if the state does not fit this machine (its devices differ).
    pub fn restore_state(&mut self, s: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let kinds = |fs: &[Function]| -> Vec<&'static str> {
            fs.iter()
                .map(|f| match f {
                    Function::Blk(_) => "disk",
                    Function::Net(_) => "network card",
                    Function::Console(_) => "console",
                    Function::Gpu(_) => "GPU",
                    Function::Input(_) => "input device",
                    Function::Scsi(_) => "CD/DVD drive",
                })
                .collect()
        };
        if s.cpus.len() != self.cpus.len() {
            return Err(format!(
                "the machine's hardware changed since its state was saved (processors: {} then, {} now)",
                s.cpus.len(),
                self.cpus.len()
            ));
        }
        if kinds(&s.pci.functions) != kinds(&self.pci.functions) {
            return Err(format!(
                "the machine's hardware changed since its state was saved (PCI devices: {:?} then, {:?} now)",
                kinds(&s.pci.functions),
                kinds(&self.pci.functions)
            ));
        }
        if s.flash.is_some() != self.flash.is_some() {
            return Err(
                "the machine's hardware changed since its state was saved (the variable store)"
                    .into(),
            );
        }
        self.boot_ns = (self.clock)().wrapping_sub(s.now);
        self.cpus = s.power;
        self.gic = s.gic;
        self.timers = s.timers;
        self.uart = s.uart;
        self.rtc = s.rtc;
        self.gpio = s.gpio;
        self.fw_cfg.restore(s.fw_cfg);
        if let (Some(mine), Some(saved)) = (self.flash.as_mut(), s.flash) {
            mine.restore(saved);
        }
        let mem = self.mem.clone();
        self.pci.restore(s.pci, &mem);
        self.changed();
        Ok(s.cpus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tm_devices::Signal;
    use tm_devices::virtio::{VirtioBlk, VirtioInput};
    use tm_memory::PhysMem;

    /// A machine with two processors, a disk and a keyboard; its clock starts at `t`.
    fn machine(t: u64) -> Virt {
        let ram = 64 << 20;
        let clock = Arc::new(AtomicU64::new(t));
        let mem = PhysMem::alloc(ram, Virt::ram_regions(ram), None);
        let mut v = Virt::new(
            mem,
            ram,
            2,
            Arc::new(move || clock.load(Ordering::SeqCst)),
            0,
        );
        let bar = v.pci.next_bar();
        v.pci.add(Function::Blk(VirtioBlk::new(
            1 << 30,
            Arc::new(Signal::default()),
            bar,
            false,
        )));
        let bar = v.pci.next_bar();
        v.pci.add(Function::Input(VirtioInput::keyboard(bar)));
        v
    }

    /// A saved state taken onto a machine built anew gives that machine the same state, which saves to the same
    /// bytes; the time goes on from the saved one; another machine's state is refused.
    #[test]
    fn a_state_reads_back_onto_a_new_machine() {
        let mut a = machine(5_000_000_000);
        a.uart.input(b"x");
        a.timers[1].v_cval = 1234;
        a.timers[1].v_ctl = 1;
        a.cpus[1] = CpuPower::Off;
        let mut x = [0u64; 31];
        x[3] = 42;
        let cpu = ArchState {
            pc: 0xffff_8000_1234_5678,
            x,
            ..ArchState::default()
        };
        let cpus = [Some(cpu), None];
        let saved = a.save_state(&cpus);

        let mut b = machine(90_000_000_000);
        let state = SavedState::decode(&saved).unwrap();
        assert_eq!(state.cpus[0].as_ref().unwrap().pc, 0xffff_8000_1234_5678);
        let back = b.restore_state(state).unwrap();
        let again = b.save_state(&back);
        if again != saved {
            // (which field: the bytes alone say little)
            let (x, y): (ciborium::Value, ciborium::Value) = (
                ciborium::from_reader(&saved[..]).unwrap(),
                ciborium::from_reader(&again[..]).unwrap(),
            );
            if let (ciborium::Value::Map(x), ciborium::Value::Map(y)) = (x, y) {
                for ((k, a), (_, b)) in x.iter().zip(y.iter()) {
                    assert!(a == b, "the saved field {k:?} differs after a restore");
                }
            }
            panic!("the same state saves to other bytes");
        }
        assert_eq!(
            b.now() - b.boot_ns,
            a.now() - a.boot_ns,
            "the time goes on from the saved one"
        );

        let mut fewer = machine(1);
        fewer.pci.functions.pop();
        assert!(
            fewer
                .restore_state(SavedState::decode(&saved).unwrap())
                .is_err()
        );
        // a pc's state (no `arch`) is refused
        let mut pc = Vec::new();
        #[derive(Serialize)]
        struct Pc {
            format: u32,
        }
        ciborium::into_writer(&Pc { format: 2 }, &mut pc).unwrap();
        assert!(matches!(SavedState::decode(&pc), Err(why) if why.contains("another kind")));
    }
}
