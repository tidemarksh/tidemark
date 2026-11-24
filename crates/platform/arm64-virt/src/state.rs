//! The machine's state for Suspend: every processor's power and every device's registers, in the saved form every
//! machine kind shares ([`tm_machine::state`]: with the machine's time and every processor's state). Guest memory is
//! not in it (the host saves the RAM and the firmware's code). What a device holds that is not state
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

/// The version of the saved form of this machine's devices: raised whenever a saved type changes, so an older state
/// is refused instead of read wrongly.
pub const STATE_FORMAT: u32 = 2;

/// The machine kind in the saved form.
const KIND: &str = "arm64";

#[derive(Serialize)]
struct Saving<'a> {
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

/// A saved state, read back (none for a processor that is off: PSCI's CPU_ON starts it).
pub type SavedState = tm_machine::state::Saved<ArchState, Devices>;

/// The devices of a saved state.
#[derive(Deserialize)]
pub struct Devices {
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

/// Read a saved state; why it cannot be used, if it cannot.
pub fn decode(bytes: &[u8]) -> Result<SavedState, String> {
    tm_machine::state::read(bytes, KIND, STATE_FORMAT)
}

impl Virt {
    /// The machine's state with its processors' (as [`decode`] reads it back).
    pub fn save_state(&self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        let saving = Saving {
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
        let now = self.now().saturating_sub(self.boot_ns);
        tm_machine::state::save(KIND, STATE_FORMAT, now, cpus, &saving)
    }

    /// Take a saved state onto this machine, built anew from the same configuration and not run yet. The machine's
    /// time goes on from the saved one. Returns the processors' states, for their vCPUs (none: the processor is
    /// off); why not, if the state does not fit this machine (its devices differ).
    pub fn restore_state(&mut self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let (now, cpus, s) = (saved.now, saved.cpus, saved.devices);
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
        if cpus.len() != self.cpus.len() {
            return Err(format!(
                "the machine's hardware changed since its state was saved (processors: {} then, {} now)",
                cpus.len(),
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
        self.boot_ns = (self.clock)().wrapping_sub(now);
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
        Ok(cpus)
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
        let state = decode(&saved).unwrap();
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
        assert!(fewer.restore_state(decode(&saved).unwrap()).is_err());
        // a pc's state (no `arch`) is refused
        let mut pc = Vec::new();
        #[derive(Serialize)]
        struct Pc {
            format: u32,
        }
        ciborium::into_writer(&Pc { format: 2 }, &mut pc).unwrap();
        assert!(matches!(decode(&pc), Err(why) if why.contains("another kind")));
    }
}
