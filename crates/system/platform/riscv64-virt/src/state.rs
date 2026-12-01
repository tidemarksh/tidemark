//! The machine's state for Suspend: every hart's power and timer and every device's registers, in the saved form
//! every machine kind shares ([`tm_machine::state`]: with the machine's time and every hart's state). Guest memory is
//! not in it (the host saves the RAM and the firmware's code). What a device holds that is not state (the signal to
//! the disks' thread, a network card's wake, the fw_cfg items, the variable store's contents) is the fresh machine's:
//! a saved state is taken onto a machine built anew from the same configuration.

use serde::{Deserialize, Serialize};
use tm_cpu_riscv64::ArchState;
use tm_devices::ecam::{Host as Pcie, NoMsi};
use tm_devices::flash::Flash;
use tm_devices::fw_cfg::FwCfg;
use tm_devices::goldfish_rtc::GoldfishRtc;
use tm_devices::ns16550::Uart;

use crate::info::{FORMERLY, KIND};
use crate::plic::Plic;
use crate::{Hart, Model, Virt};

/// The version of the saved form of this machine's devices: raised whenever a saved type changes, so an older state
/// is refused instead of read wrongly.
pub const STATE_FORMAT: u32 = 1;

#[derive(Serialize)]
struct Saving<'a> {
    model: Model,
    harts: &'a [Hart],
    plic: &'a Plic,
    uart: &'a Uart,
    rtc: &'a GoldfishRtc,
    pci: &'a Pcie,
    fw_cfg: &'a FwCfg,
    flash: &'a Option<Flash>,
}

/// A saved state, read back (none for a hart that is stopped: HSM's HART_START starts it).
pub type SavedState = tm_machine::state::Saved<ArchState, Devices>;

/// The devices of a saved state.
#[derive(Deserialize)]
pub struct Devices {
    model: Model,
    harts: Vec<Hart>,
    plic: Plic,
    uart: Uart,
    rtc: GoldfishRtc,
    pci: Pcie,
    fw_cfg: FwCfg,
    flash: Option<Flash>,
}

/// Read a saved state; why it cannot be used, if it cannot.
pub fn decode(bytes: &[u8]) -> Result<SavedState, String> {
    tm_machine::state::read(bytes, KIND, FORMERLY, STATE_FORMAT)
}

impl Virt {
    /// The machine's state with its harts' (as [`decode`] reads it back).
    pub fn save_state(&self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        let saving = Saving {
            model: self.model,
            harts: &self.harts,
            plic: &self.plic,
            uart: &self.uart,
            rtc: &self.rtc,
            pci: &self.pci,
            fw_cfg: &self.fw_cfg,
            flash: &self.flash,
        };
        let now = self.now().saturating_sub(self.boot_ns);
        tm_machine::state::save(KIND, STATE_FORMAT, now, cpus, &saving)
    }

    /// Take a saved state onto this machine, built anew from the same configuration and not run yet. The machine's
    /// time goes on from the saved one. Returns the harts' states, for their vCPUs (none: the hart is stopped); why
    /// not, if the state does not fit this machine (its devices differ).
    pub fn restore_state(&mut self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let (now, cpus, s) = (saved.now, saved.cpus, saved.devices);
        let changed = |what: String| {
            Err(format!(
                "the machine's hardware changed since its state was saved ({what})"
            ))
        };
        if cpus.len() != self.harts.len() {
            return changed(format!(
                "harts: {} then, {} now",
                cpus.len(),
                self.harts.len()
            ));
        }
        if s.model != self.model {
            return changed(format!(
                "CPU model: {:?} then, {:?} now",
                s.model, self.model
            ));
        }
        if s.pci.bus.kinds() != self.pci.bus.kinds() {
            return changed(format!(
                "PCI devices: {:?} then, {:?} now",
                s.pci.bus.kinds(),
                self.pci.bus.kinds()
            ));
        }
        if s.flash.is_some() != self.flash.is_some() {
            return changed("the variable store".into());
        }
        self.boot_ns = (self.clock)().wrapping_sub(now);
        self.harts = s.harts;
        self.plic = s.plic;
        self.uart.restore(s.uart);
        self.rtc = s.rtc;
        self.fw_cfg.restore(s.fw_cfg);
        if let (Some(mine), Some(saved)) = (self.flash.as_mut(), s.flash) {
            mine.restore(saved);
        }
        let mem = self.mem.clone();
        self.pci.restore(s.pci, &mem);
        // (the network it is on now has not seen the guest: its cards ask it to announce itself)
        for n in self.pci.bus.nets_mut() {
            n.announce(&mut NoMsi);
        }
        Ok(cpus)
    }
}
