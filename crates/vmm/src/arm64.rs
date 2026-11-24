//! Several arm64 processors, each on its own thread, against one arm64 virt machine: [`crate::smp`]'s scheme for
//! x86 (one lock for the machine, a hint word and a kick per processor, a pausable clock), with PSCI's CPU_ON and
//! CPU_OFF in place of startup IPIs and the GIC's interrupt lines in place of the local APICs.
//!
//! A processor looks at its interrupt line only when its hint is set: by whoever raised something for it (the
//! machine's `woken` bits, under the lock), by its own writes to the GIC or the timer, and after it slept. Device
//! threads that change the machine (`with_machine`) have every line looked at again, since a device's INTx line
//! changes without telling anyone.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use tm_devices::virtio::scsi::{ScsiDone, ScsiRead, VirtioScsi};
use tm_devices::virtio::{self, Done};
use tm_engine_api::{Exit, Kick, KickReason, Vcpu};
use tm_isa_arm64::arch::{Activity, ArchState};
use tm_isa_arm64::platform::{Call, CallOutcome, SysReg};
use tm_isa_arm64::{Arm64, Platform};
use tm_platform_arm64_virt::pci::{Function, NoMsi};
use tm_platform_arm64_virt::{CNTFRQ, CpuPower, PowerRequest, Virt};

use crate::End;
use crate::disk::{Files, Running};
use crate::smp::PausableTime;

/// The longest a waiting processor sleeps before it looks again.
const MAX_IDLE: Duration = Duration::from_millis(10);

pub struct Smp {
    virt: Mutex<Virt>,
    cpus: usize,
    /// per processor: an interrupt may be signalled to it
    hints: Vec<AtomicBool>,
    kickers: Mutex<Vec<Option<Arc<dyn Kick>>>>,
    /// per processor: something happened while it sleeps
    wake: Vec<(Mutex<bool>, Condvar)>,
    stop: AtomicBool,
    end: Mutex<Option<End>>,
    /// the machine's clock and its reading at the start: the counter without the machine's lock
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// (moved by a restore: the counter goes on from the saved time)
    boot_ns: AtomicU64,
    /// the thread that serves the disks holds requests it took and has not completed
    pub io_busy: AtomicBool,
    /// the generation of the guest-physical map the processors were last told about
    map_told: AtomicU64,
    paused: Mutex<bool>,
    resumed: Condvar,
    time: Arc<PausableTime>,
    /// per processor: its state when its vCPU last came out (pc, activity, exception level, interrupt masks), for
    /// diagnosis
    last: Vec<Mutex<String>>,
    /// per processor, while the machine is paused: its state, left for a save (none inside: not started yet)
    parked: Vec<Mutex<Option<Option<ArchState>>>>,
}

impl Smp {
    pub fn new(mut virt: Virt, cpus: usize) -> Smp {
        // every reader of the machine's time goes through the pausable clock
        let time = Arc::new(PausableTime::new(virt.clock.clone()));
        let reader = time.clone();
        virt.clock = Arc::new(move || reader.now());
        Smp {
            clock: virt.clock.clone(),
            boot_ns: AtomicU64::new(virt.boot_ns),
            virt: Mutex::new(virt),
            cpus,
            hints: (0..cpus).map(|_| AtomicBool::new(true)).collect(),
            kickers: Mutex::new(vec![None; cpus]),
            wake: (0..cpus)
                .map(|_| (Mutex::new(false), Condvar::new()))
                .collect(),
            stop: AtomicBool::new(false),
            end: Mutex::new(None),
            io_busy: AtomicBool::new(false),
            map_told: AtomicU64::new(0),
            paused: Mutex::new(false),
            resumed: Condvar::new(),
            time,
            last: (0..cpus).map(|_| Mutex::new(String::new())).collect(),
            parked: (0..cpus).map(|_| Mutex::new(None)).collect(),
        }
    }

    /// The machine's state (Suspend), once the machine is paused, every processor has left its state, and no disk
    /// request is held or waiting. The machine is then frozen. None: not yet (ask again).
    pub fn try_save(&self) -> Option<Vec<u8>> {
        if !self.is_paused() {
            return None;
        }
        let mut cpus = Vec::with_capacity(self.cpus);
        for p in &self.parked {
            cpus.push(p.lock().unwrap().clone()?);
        }
        let mut virt = self.virt();
        if self.io_busy.load(SeqCst) || virt.io_waiting() {
            return None;
        }
        let saved = virt.save_state(&cpus);
        virt.frozen = true;
        Some(saved)
    }

    /// The saving was given up: the machine takes input again (resume it to run).
    pub fn unfreeze(&self) {
        self.virt().frozen = false;
    }

    /// Take a saved state onto this machine, built anew from the same configuration, before its processors run.
    /// Returns the processors' states, for their vCPUs (none: the processor is off until CPU_ON).
    pub fn restore(
        &self,
        saved: tm_platform_arm64_virt::state::SavedState,
    ) -> Result<Vec<Option<ArchState>>, String> {
        let mut virt = self.virt();
        let cpus = virt.restore_state(saved)?;
        self.boot_ns.store(virt.boot_ns, SeqCst);
        // (every processor looks for an interrupt the restored machine holds for it)
        for h in &self.hints {
            h.store(true, SeqCst);
        }
        Ok(cpus)
    }

    /// Stop here while the machine is paused, leaving the processor's state for a save.
    fn park(&self, k: usize, state: Option<ArchState>) {
        *self.parked[k].lock().unwrap() = Some(state);
        self.wait_while_paused();
        *self.parked[k].lock().unwrap() = None;
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    /// The machine (one lock for the whole machine).
    pub fn virt(&self) -> MutexGuard<'_, Virt> {
        self.virt.lock().unwrap()
    }

    fn notify(&self, k: usize) {
        *self.wake[k].0.lock().unwrap() = true;
        self.wake[k].1.notify_all();
    }

    /// After anything was done to the machine under its lock by processor `me` (or by nobody): pass on what was
    /// raised for processors, and a request to power off or reset.
    fn after(&self, virt: &mut Virt, me: Option<usize>) {
        let map = virt.mem.generation();
        if self.map_told.swap(map, SeqCst) != map {
            for kick in self.kickers.lock().unwrap().iter().flatten() {
                kick.kick(KickReason::Interrupt);
            }
        }
        let woken = std::mem::take(&mut virt.woken);
        if woken != 0 {
            let kickers = self.kickers.lock().unwrap();
            for k in (0..self.cpus).filter(|k| woken >> k & 1 != 0) {
                self.hints[k].store(true, SeqCst);
                if Some(k) != me {
                    if let Some(kick) = &kickers[k] {
                        kick.kick(KickReason::Interrupt);
                    }
                    self.notify(k);
                }
            }
        }
        match virt.power {
            Some(PowerRequest::Off) => self.finish(End::PowerOff),
            Some(PowerRequest::Reset) => self.finish(End::Reset),
            None => {}
        }
    }

    /// Do something to the machine from outside the processors (a device's thread); every processor's interrupt line
    /// is looked at again afterwards, and what was raised passed on.
    pub fn with_machine<R>(&self, f: impl FnOnce(&mut Virt) -> R) -> R {
        let mut virt = self.virt();
        let r = f(&mut virt);
        virt.changed();
        for k in 0..self.cpus {
            if virt.irq_pending(k) {
                virt.woken |= 1 << k;
            }
        }
        self.after(&mut virt, None);
        r
    }

    /// End the run: every processor stops at its next instruction boundary.
    pub fn finish(&self, end: End) {
        self.end.lock().unwrap().get_or_insert(end);
        self.stop.store(true, SeqCst);
        for kick in self.kickers.lock().unwrap().iter().flatten() {
            kick.kick(KickReason::Stop);
        }
        for k in 0..self.cpus {
            self.notify(k);
        }
        let _paused = self.paused.lock().unwrap();
        self.resumed.notify_all();
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(SeqCst)
    }

    /// Pause the machine: its clock stands still, every processor stops at its next instruction boundary and waits.
    pub fn pause(&self) {
        let mut paused = self.paused.lock().unwrap();
        if *paused {
            return;
        }
        *paused = true;
        self.time.freeze();
        for kick in self.kickers.lock().unwrap().iter().flatten() {
            kick.kick(KickReason::Stop);
        }
    }

    pub fn resume(&self) {
        let mut paused = self.paused.lock().unwrap();
        if !*paused {
            return;
        }
        self.time.thaw();
        *paused = false;
        self.resumed.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *self.paused.lock().unwrap()
    }

    fn wait_while_paused(&self) {
        let mut paused = self.paused.lock().unwrap();
        while *paused && !self.stopped() {
            paused = self.resumed.wait_timeout(paused, MAX_IDLE).unwrap().0;
        }
    }

    /// The machine and the processors as they stand, for diagnosis.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for (k, l) in self.last.iter().enumerate() {
            s += &format!(
                "cpu {k} last out: {}; hint {}\n",
                l.lock().unwrap(),
                self.hints[k].load(SeqCst)
            );
        }
        s + &self.virt().describe()
    }

    /// Why the run ended (once every processor's thread has returned).
    pub fn end(&self) -> End {
        self.end.lock().unwrap().clone().unwrap_or(End::Interrupted)
    }

    /// Look at the timers and the interrupt lines. To be called every millisecond or so.
    pub fn poll(&self) {
        let mut virt = self.virt();
        virt.poll();
        self.after(&mut virt, None);
    }

    /// True: woken; false: the time passed.
    fn sleep(&self, k: usize, at_most: Duration) -> bool {
        let (flag, cv) = &self.wake[k];
        let mut woken = flag.lock().unwrap();
        if !*woken {
            woken = cv.wait_timeout(woken, at_most).unwrap().0;
        }
        std::mem::take(&mut *woken)
    }

    /// A start asked for processor `k` by PSCI's CPU_ON: the state it starts in.
    fn take_start(&self, k: usize) -> Option<ArchState> {
        let mut virt = self.virt();
        match virt.cpus[k] {
            CpuPower::Starting { entry, context } => {
                virt.cpus[k] = CpuPower::On;
                Some(virt.start_state(k, entry, context))
            }
            _ => None,
        }
    }

    /// Run processor `k` until the run ends.
    pub fn run<V: Vcpu<Isa = Arm64> + ?Sized>(&self, k: usize, vcpu: &mut V) {
        self.kickers.lock().unwrap()[k] = Some(vcpu.kicker());
        let mut port = Port { smp: self, k };
        while !self.stopped() {
            if self.is_paused() {
                self.park(k, Some(vcpu.state()));
                continue;
            }
            let exit = vcpu.run(&mut port);
            {
                let st = vcpu.state();
                *self.last[k].lock().unwrap() = format!(
                    "pc {:#x} {:?} EL{} daif {:#x} {exit:?}",
                    st.pc, st.activity, st.pstate.el, st.pstate.daif
                );
            }
            match exit {
                Exit::Stopped => {}
                Exit::Halted => {
                    if vcpu.state().activity == Activity::Off {
                        // turned off (PSCI CPU_OFF): until CPU_ON starts it again
                        while !self.stopped() {
                            if let Some(st) = self.take_start(k) {
                                vcpu.set_state(&st);
                                break;
                            }
                            self.sleep(k, MAX_IDLE);
                        }
                        continue;
                    }
                    // waiting for an interrupt (WFI): until one is signalled or its timer is due
                    let wait = {
                        let mut virt = self.virt();
                        virt.changed();
                        let up = virt.irq_pending(k);
                        let next = virt.next_timer_ns(k);
                        let now = virt.now();
                        self.after(&mut virt, Some(k));
                        if up || self.hints[k].load(SeqCst) {
                            Duration::ZERO
                        } else {
                            next.map_or(MAX_IDLE, |n| {
                                Duration::from_nanos(n.saturating_sub(now)).min(MAX_IDLE)
                            })
                        }
                    };
                    if !wait.is_zero() {
                        self.sleep(k, wait);
                    }
                    self.hints[k].store(true, SeqCst);
                }
                Exit::Shutdown => self.finish(End::Shutdown),
                Exit::Unsupported { rip, what } => self.finish(End::Unsupported { rip, what }),
            }
        }
    }

    /// A processor other than the first: it is off until PSCI's CPU_ON starts it; then the vCPU is made from the
    /// state it starts in, and run. Returns the vCPU, if it was started.
    pub fn run_ap<V: Vcpu<Isa = Arm64>>(
        &self,
        k: usize,
        make: impl FnOnce(ArchState) -> V,
    ) -> Option<V> {
        let state = loop {
            if self.stopped() {
                return None;
            }
            if self.is_paused() {
                self.park(k, None);
                continue;
            }
            if let Some(st) = self.take_start(k) {
                break st;
            }
            self.sleep(k, MAX_IDLE);
        };
        let mut vcpu = make(state);
        self.run(k, &mut vcpu);
        Some(vcpu)
    }
}

/// The machine as processor `k` sees it.
pub struct Port<'a> {
    smp: &'a Smp,
    k: usize,
}

impl Port<'_> {
    fn with<R>(&mut self, f: impl FnOnce(&mut Virt, usize) -> R) -> R {
        let mut virt = self.smp.virt();
        let r = f(&mut virt, self.k);
        self.smp.after(&mut virt, Some(self.k));
        r
    }
    /// (something of this processor's own interrupt state may have changed: it looks again)
    fn own(&mut self) {
        self.smp.hints[self.k].store(true, SeqCst);
    }
}

/// CNTFRQ_EL0, CNTPCT_EL0, CNTVCT_EL0: read without the machine's lock (they are read very often).
const fn counter_reg(op2: u32) -> SysReg {
    SysReg::new(3, 3, 14, 0, op2)
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        let r = self.with(|v, k| v.mmio_read(k, addr, size));
        // (a read may change a device's line: the PL011's receive register, a virtio ISR)
        self.own();
        r
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        self.with(|v, k| v.mmio_write(k, addr, size, value));
        self.own();
    }
    fn sysreg_read(&mut self, reg: SysReg) -> Option<u64> {
        if reg == counter_reg(0) {
            return Some(CNTFRQ);
        }
        if reg == counter_reg(1) || reg == counter_reg(2) {
            let ns = (self.smp.clock)().saturating_sub(self.smp.boot_ns.load(SeqCst));
            return Some((ns as u128 * CNTFRQ as u128 / 1_000_000_000) as u64);
        }
        let r = self.with(|v, k| v.sysreg_read(k, reg));
        self.own();
        r
    }
    fn sysreg_write(&mut self, reg: SysReg, value: u64) -> Option<()> {
        let r = self.with(|v, k| v.sysreg_write(k, reg, value));
        self.own();
        r
    }
    fn call(&mut self, kind: Call, imm: u16, x: &mut [u64; 31]) -> CallOutcome {
        if kind != Call::Hvc || imm != 0 {
            return CallOutcome::Undefined;
        }
        self.with(|v, k| v.psci(k, x))
    }
    fn irq_pending(&mut self) -> bool {
        if !self.smp.hints[self.k].load(SeqCst) {
            return false;
        }
        let mut virt = self.smp.virt();
        let (irq, fiq) = (virt.irq_pending(self.k), virt.fiq_pending(self.k));
        if !irq && !fiq {
            // (under the lock: whoever raises one next sets the hint after this)
            self.smp.hints[self.k].store(false, SeqCst);
        }
        irq
    }
    fn fiq_pending(&mut self) -> bool {
        if !self.smp.hints[self.k].load(SeqCst) {
            return false;
        }
        self.smp.virt().fiq_pending(self.k)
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

impl Running for Smp {
    type Machine = Virt;
    fn with_files<R>(&self, f: impl FnOnce(&mut Virt) -> R) -> R {
        self.with_machine(f)
    }
    fn stopped(&self) -> bool {
        Smp::stopped(self)
    }
    fn io_busy(&self) -> &AtomicBool {
        &self.io_busy
    }
}
