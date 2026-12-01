//! The PC as the scheduler and the files thread see it ([`tm_machine::Machine`], [`tm_machine::Files`]).

use tm_cpu_x86_64::arch::{Activity, ArchState, rflags};
use tm_cpu_x86_64::{Platform, X86_64};
use tm_devices::ahci::{CdDone, CdRead};
use tm_devices::virtio::VirtioGpu;
use tm_devices::virtio::{self, Done};
use tm_machine::{Clock, Cpu, Files, Front, Idle, Machine, PowerRequest, Shown};
use tm_memory::PhysMem;

use crate::cpu::Port;
use crate::{Q35, SavedState};

impl Machine for Q35 {
    type Isa = X86_64;
    type Saved = SavedState;

    fn clock(&self) -> Clock {
        self.clock.clone()
    }
    fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }
    fn boot_ns(&self) -> u64 {
        self.boot_host_ns
    }
    fn mem(&self) -> &PhysMem {
        &self.mem
    }

    fn take_woken(&mut self) -> u64 {
        std::mem::take(&mut self.lapic.woken)
    }
    /// an INIT or a startup IPI changes the processor's state
    fn must_stop(&self, k: usize) -> bool {
        self.lapic.v[k].init || self.lapic.v[k].sipi.is_some()
    }
    fn power(&self) -> Option<PowerRequest> {
        self.power
    }

    /// An INIT resets the processor (to wait for a startup IPI); a startup IPI starts a waiting one in real mode, at
    /// the page it names. A processor not made yet starts from the reset state.
    fn take_start(&mut self, k: usize, st: Option<&ArchState>) -> Option<ArchState> {
        let l = &mut self.lapic.v[k];
        let (init, sipi) = (std::mem::take(&mut l.init), l.sipi.take());
        let Some(st) = st else {
            return sipi.map(|v| {
                let mut st = ArchState::default();
                st.start_at(v);
                st
            });
        };
        let mut st = st.clone();
        if init {
            st = st.after_init();
        }
        if let Some(v) = sipi.filter(|_| st.activity == Activity::WaitForSipi) {
            st.start_at(v);
        }
        (init || sipi.is_some()).then_some(st)
    }
    /// waiting for a startup IPI, or halted with interrupts off (only an INIT or a startup IPI from another
    /// processor wakes it)
    fn dormant(st: &ArchState) -> bool {
        st.activity == Activity::WaitForSipi
            || (st.activity == Activity::Halted && st.rflags & rflags::IF == 0)
    }
    fn pc(st: &ArchState) -> u64 {
        st.rip
    }
    fn describe_cpu(st: &ArchState) -> String {
        format!(
            "rip {:#x} if {} activity {:?}",
            st.rip,
            st.rflags & rflags::IF != 0,
            st.activity
        )
    }
    /// (its own local APIC timer is looked at first)
    fn idle(&mut self, k: usize) -> Idle {
        Q35::poll(self);
        Idle {
            up: false,
            next_ns: Some(self.lapic.v[k].next_ns),
            now: self.now,
        }
    }

    fn poll(&mut self) {
        Q35::poll(self);
    }
    fn describe(&mut self) -> String {
        format!(
            "{}unknown ports {:x?}\n",
            Q35::describe(self),
            self.unknown_ports
        )
    }

    fn io_waiting(&self) -> bool {
        Q35::io_waiting(self)
    }
    fn prepare_save(&mut self) -> Result<bool, String> {
        Q35::prepare_save(self)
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
        crate::q35::decode_state(bytes)
    }

    fn with_port<R>(cpu: Cpu<'_, Q35>, f: impl FnOnce(&mut (dyn Platform + '_)) -> R) -> R {
        f(&mut Port { cpu })
    }
}

impl Files for Q35 {
    type Cd = CdRead;
    fn take_disk_requests(&mut self, disks: usize) -> Vec<Vec<virtio::Request>> {
        let mem = self.mem.clone();
        self.pci
            .blks_mut()
            .take(disks)
            .map(|b| b.take_requests(&mem))
            .collect()
    }
    fn take_cd_reads(&mut self) -> Vec<CdRead> {
        self.ahci.take_reads()
    }
    fn complete(&mut self, done: &[Vec<Done>], read: &[CdDone]) {
        let Q35 {
            pci,
            ahci,
            lapic,
            mem,
            ..
        } = self;
        for (b, done) in pci.blks_mut().zip(done) {
            if !done.is_empty() {
                b.complete(mem, done, lapic);
            }
        }
        if !read.is_empty() {
            ahci.complete(mem, read, lapic);
        }
    }
    fn take_vars_dirty(&mut self) -> Vec<(usize, Vec<u8>)> {
        self.flash
            .as_mut()
            .map(|f| f.take_dirty())
            .unwrap_or_default()
    }
}

impl Front for Q35 {
    fn console_size(&mut self, cols: u16, rows: u16) {
        Q35::console_size(self, cols, rows);
    }
    fn prefer_screen(&mut self, width: u32, height: u32) {
        Q35::prefer_screen(self, width, height);
    }
    fn screen(&self) -> Option<Shown> {
        Q35::screen(self)
    }
    fn tablet_in_use(&mut self) -> bool {
        self.pci.input().is_some_and(|t| t.in_use())
    }
    fn gpu(&self) -> Option<&VirtioGpu> {
        self.pci.gpu()
    }
    fn pointer(&mut self, x: i32, y: i32, buttons: u32) {
        Q35::pointer(self, x, y, buttons);
    }
    fn mouse(&mut self, dx: i32, dy: i32, buttons: u32) {
        Q35::mouse(self, dx, dy, buttons);
    }
    fn wheel(&mut self, steps: i32) {
        Q35::wheel(self, steps);
    }
    fn key(&mut self, bytes: &[u8]) -> bool {
        Q35::key(self, bytes)
    }
    fn power_button(&mut self) {
        Q35::power_button(self);
    }
    fn sysrq(&mut self, key: u8) {
        self.serial_sysrq(key);
    }
    fn nic_take(&mut self, k: usize) -> Option<Vec<u8>> {
        self.pci.nets_mut().nth(k).and_then(|n| n.take())
    }
    fn nic_receive(&mut self, k: usize, frame: &[u8]) {
        Q35::nic_receive(self, k, frame);
    }
}
