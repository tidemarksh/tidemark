//! The machine's state for Suspend: every processor's architectural state, every device's registers, the machine's
//! time and its own few latches, as one self-describing document (CBOR, through serde). Guest memory is not in it (the
//! host saves the RAM and the frame buffer itself). What a device holds that is not state (the signal to the thread
//! that serves it, the fw_cfg items, the variable store's contents) is the fresh machine's: a saved state is taken
//! onto a machine built anew from the same configuration.

use serde::{Deserialize, Serialize};
use tm_devices::ahci::Ahci;
use tm_devices::mc146818::Rtc;
use tm_devices::ns16550::Uart;
use tm_devices::vga::StdVga;
use tm_devices::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioNet, VirtioTablet};
use tm_isa_x86_64::arch::ArchState;

use super::Pc;
use crate::apic::{Ioapic, Lapics};
use crate::flash::Flash;
use crate::fw_cfg::FwCfg;
use crate::hpet::Hpet;
use crate::kbc::Kbc;
use crate::pic::Pics;
use crate::pit::Pit;
use crate::q35::{Lpc, Mch, Pm};

/// The version of the saved form: raised whenever a saved type changes, so an older state is refused instead of
/// read wrongly.
pub const STATE_FORMAT: u32 = 2;

#[derive(Serialize)]
struct Saving<'a> {
    format: u32,
    now: u64,
    /// per processor: its state, or none for one that waits to be started (a startup IPI starts it)
    cpus: &'a [Option<ArchState>],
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
    blk: &'a [VirtioBlk],
    nics: &'a [VirtioNet],
    ahci: &'a Ahci,
    vga: &'a Option<StdVga>,
    gpu: &'a Option<VirtioGpu>,
    tablet: &'a Option<VirtioTablet>,
    console: &'a VirtioConsole,
    pci_addr: u32,
    reset_control: u8,
    port92: u8,
}

/// A saved state, read back.
#[derive(Deserialize)]
pub struct SavedState {
    pub format: u32,
    /// the machine's time when it was saved (ns since it booted)
    pub now: u64,
    pub cpus: Vec<Option<ArchState>>,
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
    blk: Vec<VirtioBlk>,
    nics: Vec<VirtioNet>,
    ahci: Ahci,
    vga: Option<StdVga>,
    gpu: Option<VirtioGpu>,
    tablet: Option<VirtioTablet>,
    console: VirtioConsole,
    pci_addr: u32,
    reset_control: u8,
    port92: u8,
}

impl SavedState {
    /// Read a saved state; why it cannot be used, if it cannot.
    pub fn decode(bytes: &[u8]) -> Result<SavedState, String> {
        #[derive(Deserialize)]
        struct Format {
            format: u32,
        }
        let f: Format =
            ciborium::from_reader(bytes).map_err(|e| format!("not a saved machine state ({e})"))?;
        if f.format != STATE_FORMAT {
            return Err(format!(
                "saved by another version of Tidemark (state format {}, this one reads {STATE_FORMAT})",
                f.format
            ));
        }
        ciborium::from_reader(bytes).map_err(|e| format!("the saved state cannot be read ({e})"))
    }
}

impl Pc {
    /// The machine's state with its processors' (as `SavedState::decode` reads it back).
    pub fn save_state(&self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        let saving = Saving {
            format: STATE_FORMAT,
            now: self.now,
            cpus,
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
            blk: &self.blk,
            nics: &self.nics,
            ahci: &self.ahci,
            vga: &self.vga,
            gpu: &self.gpu,
            tablet: &self.tablet,
            console: &self.console,
            pci_addr: self.pci_addr,
            reset_control: self.reset_control,
            port92: self.port92,
        };
        let mut out = Vec::new();
        ciborium::into_writer(&saving, &mut out).expect("a machine's state can be written");
        out
    }

    /// Take a saved state onto this machine, built anew from the same configuration and not run yet. The machine's
    /// time goes on from the saved one. Returns the processors' states, for their vCPUs (none: the processor waits for
    /// a startup IPI); why not, if the state does not fit this machine (its devices differ).
    pub fn restore_state(&mut self, s: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let differs = [
            ("processors", s.cpus.len(), self.cpus),
            ("disks", s.blk.len(), self.blk.len()),
            ("network cards", s.nics.len(), self.nics.len()),
            (
                "screens",
                s.vga.is_some() as usize,
                self.vga.is_some() as usize,
            ),
            (
                "virtio GPUs",
                s.gpu.is_some() as usize,
                self.gpu.is_some() as usize,
            ),
            (
                "tablets",
                s.tablet.is_some() as usize,
                self.tablet.is_some() as usize,
            ),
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
        self.now = s.now;
        self.boot_host_ns = (self.clock)() - s.now;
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
        for (mine, saved) in self.blk.iter_mut().zip(s.blk) {
            mine.restore(saved);
        }
        for (mine, saved) in self.nics.iter_mut().zip(s.nics) {
            mine.restore(saved);
        }
        self.ahci.restore(s.ahci);
        if let (Some(mine), Some(saved)) = (self.vga.as_mut(), s.vga) {
            mine.restore(saved);
        }
        self.tablet = s.tablet;
        self.console.restore(s.console);
        if let (Some(saved), Some(gpu)) = (s.gpu, self.gpu.as_mut()) {
            // (the resources' pixels are made again from their backings in guest memory, restored before this; a
            // VirGL GPU keeps its link with the GPU worker)
            gpu.restore(saved, &self.mem);
        }
        self.pci_addr = s.pci_addr;
        self.reset_control = s.reset_control;
        self.port92 = s.port92;
        self.place_frame_buffer();
        Ok(s.cpus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Layout;
    use crate::pc::{DiskSpec, Firmware, GuestData, Host, NicSpec};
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
    fn machine(t: u64) -> Pc {
        let layout = Layout::new(64 << 20, 4 << 20, 512 << 10).with_vram(16 << 20);
        let mem = PhysMem::alloc(layout.backing(), layout.regions(), None);
        Pc::new(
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
            },
            Some(Firmware {
                vars: vec![0xff; 512 << 10],
                boot_order: Vec::new(),
            }),
            Some(crate::pc::ScreenDevice::Vga),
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
        let state = SavedState::decode(&saved).unwrap();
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
        assert!(matches!(SavedState::decode(&other), Err(why) if why.contains("another version")));
        let mut fewer = machine(1);
        fewer.nics.clear();
        assert!(
            fewer
                .restore_state(SavedState::decode(&saved).unwrap())
                .is_err()
        );
    }
}
