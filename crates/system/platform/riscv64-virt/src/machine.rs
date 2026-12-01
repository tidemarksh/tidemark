//! The RISC-V virt machine as the scheduler and the files thread see it ([`tm_machine::Machine`],
//! [`tm_machine::Files`]).

use tm_cpu_riscv64::arch::{Activity, ArchState};
use tm_cpu_riscv64::{Platform, Riscv64};
use tm_devices::ecam::NoMsi;
use tm_devices::virtio::scsi::{ScsiDone, ScsiRead, VirtioScsi};
use tm_devices::virtio::{self, Done, VirtioGpu, VirtioNet};
use tm_machine::{Clock, Cpu, Files, Front, Idle, Machine, PowerRequest, Shown};
use tm_memory::PhysMem;

use crate::cpu::Port;
use crate::state::SavedState;
use crate::{HartPower, Virt};

impl Machine for Virt {
    type Isa = Riscv64;
    type Saved = SavedState;

    fn clock(&self) -> Clock {
        self.clock.clone()
    }
    fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }
    fn boot_ns(&self) -> u64 {
        self.boot_ns
    }
    fn mem(&self) -> &PhysMem {
        &self.mem
    }

    fn take_woken(&mut self) -> u64 {
        std::mem::take(&mut self.woken)
    }
    /// (a hart is started only while it is stopped: it is not running)
    fn must_stop(&self, _k: usize) -> bool {
        false
    }
    fn power(&self) -> Option<PowerRequest> {
        self.power
    }
    /// the PLIC's lines, and the harts they are up for
    fn settle(&mut self) {
        for k in 0..self.harts.len() {
            if self.lines(k) & self.harts[k].enabled != 0 {
                self.woken |= 1 << k;
            }
        }
    }

    /// A start asked by HSM's HART_START: the state it starts in.
    fn take_start(&mut self, k: usize, _st: Option<&ArchState>) -> Option<ArchState> {
        match self.harts[k].power {
            HartPower::Starting { entry, opaque } => {
                self.harts[k].power = HartPower::On;
                Some(self.start_state(k, entry, opaque))
            }
            _ => None,
        }
    }
    /// stopped (HSM's HART_STOP, or never started): until HART_START starts it
    fn dormant(st: &ArchState) -> bool {
        st.activity == Activity::Off
    }
    fn pc(st: &ArchState) -> u64 {
        st.pc
    }
    fn describe_cpu(st: &ArchState) -> String {
        format!(
            "pc {:#x} {:?} level {} sstatus {:#x} sie {:#x}",
            st.pc,
            st.activity,
            st.level,
            st.sstatus(),
            st.csr.sie
        )
    }
    fn idle(&mut self, k: usize) -> Idle {
        Idle {
            up: self.lines(k) & self.harts[k].enabled != 0,
            next_ns: self.next_timer_ns(k),
            now: self.now(),
        }
    }

    fn poll(&mut self) {
        Virt::poll(self);
    }
    fn describe(&mut self) -> String {
        Virt::describe(self)
    }

    fn io_waiting(&self) -> bool {
        Virt::io_waiting(self)
    }
    fn prepare_save(&mut self) -> Result<bool, String> {
        Virt::prepare_save(self)
    }
    fn save(&mut self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        self.save_state(cpus)
    }
    fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
    }
    fn restore(&mut self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        self.restore_state(saved)
    }
    fn decode(bytes: &[u8]) -> Result<SavedState, String> {
        crate::state::decode(bytes)
    }

    fn with_port<R>(cpu: Cpu<'_, Virt>, f: impl FnOnce(&mut (dyn Platform + '_)) -> R) -> R {
        f(&mut Port { cpu })
    }
}

impl Files for Virt {
    fn take_disk_requests(&mut self, disks: usize) -> Vec<Vec<virtio::Request>> {
        let mem = self.mem.clone();
        self.pci
            .bus
            .blks_mut()
            .take(disks)
            .map(|b| b.take_requests(&mem))
            .collect()
    }
    type Cd = ScsiRead;
    fn take_cd_reads(&mut self) -> Vec<ScsiRead> {
        let mut reads = Vec::new();
        let hosts = self.pci.bus.scsis_mut();
        for (k, s) in hosts.enumerate() {
            for mut r in s.take_reads() {
                r.drive = k;
                reads.push(r);
            }
        }
        reads
    }
    fn complete(&mut self, done: &[Vec<Done>], cds: &[ScsiDone]) {
        let mem = self.mem.clone();
        let mut hosts: Vec<&mut VirtioScsi> = self.pci.bus.scsis_mut().collect();
        for d in cds {
            if let Some(h) = hosts.get_mut(d.drive) {
                h.complete(&mem, std::slice::from_ref(d), &mut NoMsi);
            }
        }
        let blks = self.pci.bus.blks_mut();
        for (b, d) in blks.zip(done) {
            if !d.is_empty() {
                b.complete(&mem, d, &mut NoMsi);
            }
        }
    }
    fn take_vars_dirty(&mut self) -> Vec<(usize, Vec<u8>)> {
        self.flash
            .as_mut()
            .map(|f| f.take_dirty())
            .unwrap_or_default()
    }
}

impl Front for Virt {
    fn console_size(&mut self, cols: u16, rows: u16) {
        Virt::console_size(self, cols, rows);
    }
    fn prefer_screen(&mut self, width: u32, height: u32) {
        Virt::prefer_screen(self, width, height);
    }
    fn screen(&self) -> Option<Shown> {
        Virt::screen(self).map(|(width, height, stride, at, on_gpu)| Shown {
            width,
            height,
            bpp: 32,
            stride,
            at,
            // (the virtio GPU's own copy of the scanout: in the VM's memory)
            in_guest: false,
            on_gpu,
        })
    }
    fn tablet_in_use(&mut self) -> bool {
        Virt::tablet_in_use(self)
    }
    fn gpu(&self) -> Option<&VirtioGpu> {
        Virt::gpu(self)
    }
    fn pointer(&mut self, x: i32, y: i32, buttons: u32) {
        if !self.frozen {
            Virt::pointer(self, x, y, buttons);
        }
    }
    fn wheel(&mut self, steps: i32) {
        if !self.frozen {
            Virt::wheel(self, steps);
        }
    }
    fn key(&mut self, bytes: &[u8]) -> bool {
        if self.frozen {
            return false;
        }
        Virt::key(self, bytes);
        true
    }
    /// (RISC-V's virt has no power button: the keyboard's power key, which systemd-logind takes as one)
    fn power_button(&mut self) {
        if self.frozen {
            return;
        }
        let mem = self.mem.clone();
        if let Some(k) = self
            .pci
            .bus
            .inputs_mut()
            .find(|i| i.kind() == tm_devices::virtio::InputKind::Keyboard)
        {
            k.power_key(&mem, &mut NoMsi);
        }
    }
    fn sysrq(&mut self, key: u8) {
        self.uart.input_break();
        self.uart.push_input(&[key]);
    }
    fn nic_take(&mut self, k: usize) -> Option<Vec<u8>> {
        self.pci.bus.nets_mut().nth(k).and_then(|n| n.take())
    }
    fn nic_receive(&mut self, k: usize, frame: &[u8]) {
        if self.frozen {
            return;
        }
        let mem = self.mem.clone();
        let card: Option<&mut VirtioNet> = self.pci.bus.nets_mut().nth(k);
        if let Some(n) = card {
            n.receive(frame, &mem, &mut NoMsi);
        }
    }
}
