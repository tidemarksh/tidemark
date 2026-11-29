//! The machine's state for Suspend: every device's registers and the machine's own few latches, in the saved form
//! every machine kind shares ([`tm_machine::state`]: with the machine's time and every processor's state). Guest
//! memory is not in it (the host saves the RAM and the frame buffer itself). What a device holds that is not state (the signal to the thread
//! that serves it, the fw_cfg items, the variable store's contents) is the fresh machine's: a saved state is taken
//! onto a machine built anew from the same configuration.

use serde::{Deserialize, Serialize};
use tm_cpu_x86_64::arch::ArchState;
use tm_devices::ahci::Ahci;
use tm_devices::mc146818::Rtc;
use tm_devices::ns16550::Uart;
use tm_machine::pci::Bus;

use crate::Q35;
use crate::apic::{Ioapic, Lapics};
use crate::chipset::{Lpc, Mch, Pm};
use crate::flash::Flash;
use crate::fw_cfg::FwCfg;
use crate::hpet::Hpet;
use crate::kbc::Kbc;
use crate::pic::Pics;
use crate::pit::Pit;

/// The version of the saved form of this machine's devices: raised whenever a saved type changes, so an older state
/// is refused instead of read wrongly.
pub const STATE_FORMAT: u32 = 4;

use crate::info::{FORMERLY, KIND};

#[derive(Serialize)]
struct Saving<'a> {
    lapic: &'a Lapics,
    ioapic: &'a Ioapic,
    pics: &'a Pics,
    pit: &'a Pit,
    hpet: &'a Hpet,
    kbc: &'a Kbc,
    uart: &'a Uart,
    rtc: &'a Rtc,
    mch: &'a Mch,
    lpc: &'a Lpc,
    pm: &'a Pm,
    fw_cfg: &'a FwCfg,
    flash: &'a Option<Flash>,
    pci: &'a Bus,
    ahci: &'a Ahci,
    pci_addr: u32,
    reset_control: u8,
    port92: u8,
}

/// A saved state, read back (none for a processor that waits for a startup IPI).
pub type SavedState = tm_machine::state::Saved<ArchState, Devices>;

/// The devices of a saved state.
#[derive(Deserialize)]
pub struct Devices {
    lapic: Lapics,
    ioapic: Ioapic,
    pics: Pics,
    pit: Pit,
    hpet: Hpet,
    kbc: Kbc,
    uart: Uart,
    rtc: Rtc,
    mch: Mch,
    lpc: Lpc,
    pm: Pm,
    fw_cfg: FwCfg,
    flash: Option<Flash>,
    pci: Bus,
    ahci: Ahci,
    pci_addr: u32,
    reset_control: u8,
    port92: u8,
}

/// Read a saved state; why it cannot be used, if it cannot.
pub fn decode(bytes: &[u8]) -> Result<SavedState, String> {
    tm_machine::state::read(bytes, KIND, FORMERLY, STATE_FORMAT)
}

impl Q35 {
    /// The machine's state with its processors' (as [`decode`] reads it back).
    pub fn save_state(&self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        let saving = Saving {
            lapic: &self.lapic,
            ioapic: &self.ioapic,
            pics: &self.pics,
            pit: &self.pit,
            hpet: &self.hpet,
            kbc: &self.kbc,
            uart: &self.uart,
            rtc: &self.rtc,
            mch: &self.mch,
            lpc: &self.lpc,
            pm: &self.pm,
            fw_cfg: &self.fw_cfg,
            flash: &self.flash,
            pci: &self.pci,
            ahci: &self.ahci,
            pci_addr: self.pci_addr,
            reset_control: self.reset_control,
            port92: self.port92,
        };
        tm_machine::state::save(KIND, STATE_FORMAT, self.now, cpus, &saving)
    }

    /// Take a saved state onto this machine, built anew from the same configuration and not run yet. The machine's
    /// time goes on from the saved one. Returns the processors' states, for their vCPUs (none: the processor waits for
    /// a startup IPI); why not, if the state does not fit this machine (its devices differ).
    pub fn restore_state(&mut self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let (now, cpus, s) = (saved.now, saved.cpus, saved.devices);
        let differs = [
            ("processors", cpus.len(), self.cpus),
            (
                "variable stores",
                s.flash.is_some() as usize,
                self.flash.is_some() as usize,
            ),
        ];
        if let Some((what, saved, now)) = differs.iter().find(|(_, a, b)| a != b) {
            return Err(format!(
                "the machine's hardware changed since its state was saved ({what}: {saved} then, {now} now)"
            ));
        }
        if s.pci.kinds() != self.pci.kinds() {
            return Err(format!(
                "the machine's hardware changed since its state was saved (PCI devices: {:?} then, {:?} now)",
                s.pci.kinds(),
                self.pci.kinds()
            ));
        }
        self.now = now;
        self.boot_host_ns = (self.clock)() - now;
        self.lapic = s.lapic;
        self.ioapic = s.ioapic;
        self.pics = s.pics;
        self.pit = s.pit;
        self.hpet = s.hpet;
        self.kbc = s.kbc;
        self.uart.restore(s.uart);
        self.rtc = s.rtc;
        self.mch = s.mch;
        self.lpc = s.lpc;
        self.pm = s.pm;
        self.fw_cfg.restore(s.fw_cfg);
        if let (Some(mine), Some(saved)) = (self.flash.as_mut(), s.flash) {
            mine.restore(saved);
        }
        self.ahci.restore(s.ahci);
        let mem = self.mem.clone();
        self.pci.restore(s.pci, &mem);
        // (the network it is on now has not seen the guest: its cards ask it to announce itself)
        let Q35 { pci, lapic, .. } = self;
        for n in pci.nets_mut() {
            n.announce(lapic);
        }
        self.pci_addr = s.pci_addr;
        self.reset_control = s.reset_control;
        self.port92 = s.port92;
        self.place_frame_buffer();
        Ok(cpus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Layout;
    use crate::{DiskSpec, Firmware, GuestData, Host, NicSpec};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tm_devices::Signal;
    use tm_memory::PhysMem;

    struct TestHost(Arc<AtomicU64>);

    impl Host for TestHost {
        fn clock(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
            let t = self.0.clone();
            Arc::new(move || t.load(Ordering::SeqCst))
        }
        fn wall_ns(&mut self) -> u64 {
            1_795_000_000_000_000_000
        }
        fn console_out(&mut self, _: &[u8]) {}
        fn console_in(&mut self, _: &mut [u8]) -> usize {
            0
        }
        fn random(&mut self) -> u64 {
            4
        }
    }

    /// A machine as the browser builds one with UEFI, a screen, a disk, a CD drive and a network card; its host clock
    /// starts at `t`.
    fn machine(t: u64) -> Q35 {
        let layout = Layout::new(64 << 20, 4 << 20, 512 << 10).with_vram(16 << 20);
        let mem = PhysMem::alloc(layout.backing(), layout.regions(), None);
        Q35::new(
            Box::new(TestHost(Arc::new(AtomicU64::new(t)))),
            mem,
            layout,
            2,
            [7; 16],
            &[DiskSpec {
                bytes: 1 << 30,
                read_only: false,
                seed: false,
            }],
            &[Some(1 << 20)],
            Arc::new(Signal::default()),
            &[NicSpec {
                mac: [0x52, 0x54, 0, 1, 2, 3],
                wake: Arc::new(|| {}),
            }],
            GuestData {
                fw_cfg: Vec::new(),
                oem_strings: Vec::new(),
                level: tm_cpu_x86_64::model::Level::V2,
            },
            Some(Firmware {
                vars: vec![0xff; 512 << 10],
                boot_order: Vec::new(),
            }),
            Some(crate::q35::ScreenDevice::Vga),
        )
    }

    /// A saved state taken onto a machine built anew gives that machine the same state, which saves to the same
    /// bytes; the time goes on from the saved one.
    #[test]
    fn a_state_reads_back_onto_a_new_machine() {
        let mut a = machine(5_000_000_000);
        a.tick();
        a.lapic.v[0].tpr = 0x20;
        assert!(a.key(&[0x1e]));
        a.prefer_screen(1280, 800);
        a.power_button();
        a.now = 3_000_000_000;
        let mut cpu = ArchState {
            rip: 0xffff_8000_1234_5678,
            ..Default::default()
        };
        cpu.gpr[3] = 42;
        let cpus = [Some(cpu), None];
        let saved = a.save_state(&cpus);

        let mut b = machine(90_000_000_000);
        let state = decode(&saved).unwrap();
        assert_eq!(state.cpus[0].as_ref().unwrap().rip, 0xffff_8000_1234_5678);
        assert!(state.cpus[1].is_none());
        let cpus_back = b.restore_state(state).unwrap();
        assert_eq!(cpus_back.len(), 2);
        assert_eq!(
            b.save_state(&cpus_back),
            saved,
            "the same state saves to the same bytes"
        );
        // the machine's time goes on from the saved time
        b.tick();
        assert_eq!(b.now, 3_000_000_000);

        // another format, or other hardware, is refused
        let mut other = saved.clone();
        let at = other.windows(6).position(|w| w == b"format").unwrap() + 6;
        other[at] = 0x18;
        other.insert(at + 1, 99);
        assert!(matches!(decode(&other), Err(why) if why.contains("another version")));
        let mut fewer = machine(1);
        fewer
            .pci
            .devices
            .retain(|d| !matches!(d.function, tm_machine::pci::Function::Net(_)));
        assert!(fewer.restore_state(decode(&saved).unwrap()).is_err());
    }
}
