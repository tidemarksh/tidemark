//! The arm64 virt machine as the scheduler and the files thread see it ([`tm_machine::Machine`],
//! [`tm_machine::Files`]).

use tm_devices::virtio::scsi::{ScsiDone, ScsiRead, VirtioScsi};
use tm_devices::virtio::{self, Done};
use tm_isa_arm64::arch::{Activity, ArchState};
use tm_isa_arm64::{Arm64, Platform};
use tm_machine::{Clock, Cpu, Files, Idle, Machine, PowerRequest};
use tm_memory::PhysMem;

use crate::cpu::Port;
use crate::pci::{Function, NoMsi};
use crate::state::SavedState;
use crate::{CpuPower, Virt};

impl Machine for Virt {
    type Isa = Arm64;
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
    /// (a processor is started only while it is off: it is not running)
    fn must_stop(&self, _k: usize) -> bool {
        false
    }
    fn power(&self) -> Option<PowerRequest> {
        self.power
    }
    /// the interrupt controller's lines, and the processors they are up for
    fn settle(&mut self) {
        self.changed();
        for k in 0..self.cpus.len() {
            if self.irq_pending(k) {
                self.woken |= 1 << k;
            }
        }
    }

    /// A start asked by PSCI's CPU_ON: the state it starts in.
    fn take_start(&mut self, k: usize, _st: Option<&ArchState>) -> Option<ArchState> {
        match self.cpus[k] {
            CpuPower::Starting { entry, context } => {
                self.cpus[k] = CpuPower::On;
                Some(self.start_state(k, entry, context))
            }
            _ => None,
        }
    }
    /// turned off (PSCI CPU_OFF): until CPU_ON starts it again
    fn dormant(st: &ArchState) -> bool {
        st.activity == Activity::Off
    }
    fn pc(st: &ArchState) -> u64 {
        st.pc
    }
    fn describe_cpu(st: &ArchState) -> String {
        format!(
            "pc {:#x} {:?} EL{} daif {:#x}",
            st.pc, st.activity, st.pstate.el, st.pstate.daif
        )
    }
    fn idle(&mut self, k: usize) -> Idle {
        self.changed();
        Idle {
            up: self.irq_pending(k),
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
    fn save(&mut self, cpus: &[Option<ArchState>]) -> Vec<u8> {
        self.save_state(cpus)
    }
    fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
    }
    fn restore(&mut self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        self.restore_state(saved)
    }

    fn with_port<R>(cpu: Cpu<'_, Virt>, f: impl FnOnce(&mut (dyn Platform + '_)) -> R) -> R {
        f(&mut Port { cpu })
    }
}

impl Files for Virt {
    fn take_disk_requests(&mut self, disks: usize) -> Vec<Vec<virtio::Request>> {
        let mem = self.mem.clone();
        self.pci
            .functions
            .iter_mut()
            .filter_map(|f| match f {
                Function::Blk(b) => Some(b),
                _ => None,
            })
            .take(disks)
            .map(|b| b.take_requests(&mem))
            .collect()
    }
    type Cd = ScsiRead;
    fn take_cd_reads(&mut self) -> Vec<ScsiRead> {
        let mut reads = Vec::new();
        let hosts = self.pci.functions.iter_mut().filter_map(|f| match f {
            Function::Scsi(s) => Some(s),
            _ => None,
        });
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
        let mut hosts: Vec<&mut VirtioScsi> = self
            .pci
            .functions
            .iter_mut()
            .filter_map(|f| match f {
                Function::Scsi(s) => Some(s),
                _ => None,
            })
            .collect();
        for d in cds {
            if let Some(h) = hosts.get_mut(d.drive) {
                h.complete(&mem, std::slice::from_ref(d), &mut NoMsi);
            }
        }
        let blks = self.pci.functions.iter_mut().filter_map(|f| match f {
            Function::Blk(b) => Some(b),
            _ => None,
        });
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
