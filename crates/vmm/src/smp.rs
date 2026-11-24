//! Several processors, each on its own thread, against one machine.
//!
//! The machine is behind one lock; a processor reaches it through its [`Port`]. An interrupt raised for another
//! processor (an IPI, a device interrupt routed to it, its timer) reaches that processor through a hint word and
//! its [`Kick`]. The devices are looked at by whoever calls [`Smp::poll`] periodically (a thread of its own), so
//! a processor that runs is never stopped only to look at them.
//!
//! The machine can be paused: every processor stops at its next instruction boundary and waits, and the machine's
//! clock stands still until it is resumed, so the guest sees no time pass (as QEMU's `stop` and `cont`).
//!
//! A paused machine can be saved (Suspend): each processor leaves its state when it stops; once all have, and the
//! thread that serves the disks holds no request, the machine's state is taken and the machine frozen (nothing from
//! outside changes it until it stops). A saved state is taken onto a machine built anew before its processors run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use tm_engine_api::{Exit, Kick, KickReason, Vcpu};
use tm_isa_x86_64::arch::{Activity, ArchState, rflags};
use tm_isa_x86_64::{Platform, X86_64};
use tm_platform_pc::apic::LAPIC_BASE;
use tm_platform_pc::{Pc, PowerRequest, SavedState};

use crate::End;

/// The longest a halted processor sleeps before it looks again.
const MAX_IDLE: Duration = Duration::from_millis(10);

pub struct Smp {
    pc: Mutex<Pc>,
    cpus: usize,
    /// per processor: an interrupt may be deliverable (set under the machine's lock by whoever raises one; cleared
    /// by the processor when it has looked and found none)
    hints: Vec<AtomicBool>,
    kickers: Mutex<Vec<Option<Arc<dyn Kick>>>>,
    /// per processor: something happened while it sleeps (halted, or waiting to be started)
    wake: Vec<(Mutex<bool>, Condvar)>,
    stop: AtomicBool,
    end: Mutex<Option<End>>,
    /// processors that halted with interrupts off (bit per processor): nothing wakes them
    dead: AtomicU64,
    /// per processor: an INIT or a startup IPI was sent to it (taken between two runs of its vCPU)
    start: Vec<AtomicBool>,
    /// the machine's clock and the time it was started at: the time-stamp counter without the machine's lock
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    boot_ns: AtomicU64,
    /// per processor, while the machine is paused: its state once it stopped (none inside: it waits for a startup
    /// IPI); none: it has not stopped yet
    parked: Vec<Mutex<Option<Option<ArchState>>>>,
    /// the thread that serves the disks holds requests it took and has not completed
    pub io_busy: AtomicBool,
    /// the generation of the guest-physical map the processors were last told about
    map_told: AtomicU64,
    /// the machine is paused: the processors wait on `resumed`
    paused: Mutex<bool>,
    resumed: Condvar,
    time: Arc<PausableTime>,
    /// per processor: its state when its vCPU last came out (rip, interrupt flag, activity, why), for diagnosis
    last: Vec<Mutex<String>>,
}

/// The machine's clock: the host's, less the time the machine spent paused; while paused, it stands still. (The
/// arm64 machine's scheduler, `crate::arm64`, uses it too.)
pub(crate) struct PausableTime {
    host: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// while paused: the time it stands at (0: running)
    frozen: AtomicU64,
    /// how far behind the host's clock it is (the time spent paused)
    behind: AtomicU64,
    /// the latest time given: no thread is given an earlier one
    last: AtomicU64,
}

impl PausableTime {
    pub(crate) fn new(host: Arc<dyn Fn() -> u64 + Send + Sync>) -> PausableTime {
        PausableTime {
            host,
            frozen: AtomicU64::new(0),
            behind: AtomicU64::new(0),
            last: AtomicU64::new(0),
        }
    }

    pub(crate) fn now(&self) -> u64 {
        let frozen = self.frozen.load(SeqCst);
        let t = if frozen != 0 {
            frozen
        } else {
            (self.host)() - self.behind.load(SeqCst)
        };
        self.last.fetch_max(t, SeqCst).max(t)
    }

    pub(crate) fn freeze(&self) {
        let t = self.now();
        self.frozen.store(t.max(1), SeqCst);
    }

    pub(crate) fn thaw(&self) {
        let frozen = self.frozen.load(SeqCst);
        if frozen == 0 {
            return;
        }
        // (the new distance first: until `frozen` is cleared, readers still see the time it stands at)
        self.behind.store((self.host)() - frozen, SeqCst);
        self.frozen.store(0, SeqCst);
    }
}

impl Smp {
    pub fn new(mut pc: Pc, cpus: usize) -> Smp {
        // every reader of the machine's time (the devices, the time-stamp counter) goes through the pausable clock
        let time = Arc::new(PausableTime {
            host: pc.clock.clone(),
            frozen: AtomicU64::new(0),
            behind: AtomicU64::new(0),
            last: AtomicU64::new(0),
        });
        let reader = time.clone();
        pc.clock = Arc::new(move || reader.now());
        Smp {
            time,
            paused: Mutex::new(false),
            resumed: Condvar::new(),
            clock: pc.clock.clone(),
            boot_ns: AtomicU64::new(pc.boot_host_ns),
            parked: (0..cpus).map(|_| Mutex::new(None)).collect(),
            last: (0..cpus).map(|_| Mutex::new(String::new())).collect(),
            io_busy: AtomicBool::new(false),
            pc: Mutex::new(pc),
            cpus,
            hints: (0..cpus).map(|_| AtomicBool::new(false)).collect(),
            kickers: Mutex::new(vec![None; cpus]),
            wake: (0..cpus)
                .map(|_| (Mutex::new(false), Condvar::new()))
                .collect(),
            stop: AtomicBool::new(false),
            end: Mutex::new(None),
            dead: AtomicU64::new(0),
            start: (0..cpus).map(|_| AtomicBool::new(false)).collect(),
            map_told: AtomicU64::new(0),
        }
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    /// The machine (one lock for the whole machine).
    pub fn pc(&self) -> MutexGuard<'_, Pc> {
        self.pc.lock().unwrap()
    }

    fn notify(&self, k: usize) {
        *self.wake[k].0.lock().unwrap() = true;
        self.wake[k].1.notify_all();
    }

    /// After anything was done to the machine under its lock by processor `me` (or by nobody): pass on the
    /// interrupts raised for processors, and a request to power off or reset.
    fn after(&self, pc: &mut Pc, me: Option<usize>) {
        // the guest-physical map changed: every processor looks (its engine drops what it translated from the map)
        let map = pc.mem.generation();
        if self.map_told.swap(map, SeqCst) != map {
            for kick in self.kickers.lock().unwrap().iter().flatten() {
                kick.kick(KickReason::Interrupt);
            }
        }
        let woken = std::mem::take(&mut pc.lapic.woken);
        if woken != 0 {
            let kickers = self.kickers.lock().unwrap();
            for k in (0..self.cpus).filter(|k| woken >> k & 1 != 0) {
                self.hints[k].store(true, SeqCst);
                // (an INIT or a startup IPI changes the processor's state: it stops to take it)
                let start = pc.lapic.v[k].init || pc.lapic.v[k].sipi.is_some();
                if start {
                    self.start[k].store(true, SeqCst);
                }
                if Some(k) != me || start {
                    if let Some(kick) = &kickers[k] {
                        kick.kick(if start {
                            KickReason::Stop
                        } else {
                            KickReason::Interrupt
                        });
                    }
                    self.notify(k);
                }
            }
        }
        match pc.power {
            Some(PowerRequest::Off) => self.finish(End::PowerOff),
            Some(PowerRequest::Reset) => self.finish(End::Reset),
            None => {}
        }
    }

    /// Do something to the machine from outside the processors (a device's thread), then pass on the interrupts it
    /// raised.
    pub fn with_machine<R>(&self, f: impl FnOnce(&mut Pc) -> R) -> R {
        let mut pc = self.pc();
        let r = f(&mut pc);
        self.after(&mut pc, None);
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

    /// Pause the machine: its clock stands still, and every processor stops at its next instruction boundary and
    /// waits for [`Smp::resume`].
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

    /// Resume a paused machine where it stood.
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

    /// The machine's state, if it can be taken now: it is paused, every processor has stopped and left its state,
    /// and no disk request is held or waiting. The machine is then frozen. None: not yet (ask again).
    pub fn try_save(&self) -> Option<Vec<u8>> {
        if !self.is_paused() {
            return None;
        }
        let mut cpus = Vec::with_capacity(self.cpus);
        for p in &self.parked {
            cpus.push(p.lock().unwrap().clone()?);
        }
        let mut pc = self.pc();
        if self.io_busy.load(SeqCst) || pc.io_waiting() {
            return None;
        }
        let saved = pc.save_state(&cpus);
        pc.frozen = true;
        Some(saved)
    }

    /// The saving was given up: the machine takes input again (resume it to run).
    pub fn unfreeze(&self) {
        self.pc().frozen = false;
    }

    /// Take a saved state onto this machine, built anew from the same configuration, before its processors run.
    /// Returns the processors' states, for their vCPUs (none: the processor waits for a startup IPI).
    pub fn restore(&self, saved: SavedState) -> Result<Vec<Option<ArchState>>, String> {
        let mut pc = self.pc();
        let cpus = pc.restore_state(saved)?;
        self.boot_ns.store(pc.boot_host_ns, SeqCst);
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

    /// Wait while the machine is paused (and not stopped).
    fn wait_while_paused(&self) {
        let mut paused = self.paused.lock().unwrap();
        while *paused && !self.stopped() {
            paused = self.resumed.wait_timeout(paused, MAX_IDLE).unwrap().0;
        }
    }

    /// Each processor's last exit and hint, and the machine's interrupt controllers and devices, for diagnosis.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for (k, l) in self.last.iter().enumerate() {
            s += &format!(
                "cpu {k} last out: {}; hint {}; asleep-dead {}\n",
                l.lock().unwrap(),
                self.hints[k].load(SeqCst),
                self.dead.load(SeqCst) >> k & 1
            );
        }
        s + &self.pc().describe()
    }

    /// Why the run ended (once every processor's thread has returned).
    pub fn end(&self) -> End {
        self.end.lock().unwrap().clone().unwrap_or(End::Interrupted)
    }

    /// Look at the devices: timers, the console. To be called every millisecond or so.
    pub fn poll(&self) {
        let mut pc = self.pc();
        pc.poll();
        self.after(&mut pc, None);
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

    /// An INIT or a startup IPI sent to processor `k`: taken between two runs of its vCPU. True: the processor waits
    /// for a startup IPI.
    fn take_init_sipi<V: Vcpu<Isa = X86_64> + ?Sized>(
        &self,
        k: usize,
        vcpu: &mut V,
        waiting: bool,
    ) -> bool {
        if !self.start[k].swap(false, SeqCst) {
            return waiting;
        }
        let (init, sipi) = {
            let mut pc = self.pc();
            let l = &mut pc.lapic.v[k];
            (std::mem::take(&mut l.init), l.sipi.take())
        };
        let mut st = vcpu.state();
        if init {
            st = st.after_init();
        }
        if let Some(v) = sipi.filter(|_| st.activity == Activity::WaitForSipi) {
            st.start_at(v);
        }
        if init || sipi.is_some() {
            vcpu.set_state(&st);
        }
        st.activity == Activity::WaitForSipi
    }

    /// Run processor `k` until the run ends.
    pub fn run<V: Vcpu<Isa = X86_64> + ?Sized>(&self, k: usize, vcpu: &mut V) {
        self.kickers.lock().unwrap()[k] = Some(vcpu.kicker());
        let mut port = Port { smp: self, k };
        let mut waiting = vcpu.state().activity == Activity::WaitForSipi;
        while !self.stopped() {
            if self.is_paused() {
                self.park(k, Some(vcpu.state()));
                continue;
            }
            waiting = self.take_init_sipi(k, vcpu, waiting);
            if waiting {
                self.sleep(k, MAX_IDLE);
                continue;
            }
            let exit = vcpu.run(&mut port);
            {
                let st = vcpu.state();
                *self.last[k].lock().unwrap() = format!(
                    "rip {:#x} if {} activity {:?} exit {:?}",
                    st.rip,
                    st.rflags & rflags::IF != 0,
                    st.activity,
                    exit
                );
            }
            match exit {
                Exit::Stopped => {}
                Exit::Halted => {
                    if vcpu.state().rflags & rflags::IF == 0 {
                        // only an INIT or a startup IPI from another processor wakes it (firmware parks the other
                        // processors that way); the machine ends when no processor is left to send one
                        let dead = self.dead.fetch_or(1 << k, SeqCst) | 1 << k;
                        if dead.count_ones() as usize == self.cpus {
                            self.finish(End::Dead {
                                rip: vcpu.state().rip,
                            });
                        }
                        while !self.stopped() && !self.start[k].load(SeqCst) {
                            if self.is_paused() {
                                self.park(k, Some(vcpu.state()));
                                continue;
                            }
                            self.sleep(k, MAX_IDLE);
                        }
                        self.dead.fetch_and(!(1 << k), SeqCst);
                        continue;
                    }
                    // its own timer, then sleep until an interrupt is raised for it or the timer is due
                    let wait = {
                        let mut pc = self.pc();
                        pc.poll();
                        self.after(&mut pc, Some(k));
                        let (now, next) = (pc.now, pc.lapic.v[k].next_ns);
                        if self.hints[k].load(SeqCst) {
                            Duration::ZERO
                        } else {
                            Duration::from_nanos(next.saturating_sub(now)).min(MAX_IDLE)
                        }
                    };
                    if !wait.is_zero() && !self.sleep(k, wait) && wait == MAX_IDLE {
                        // (no timer of its own was due: was there an interrupt nobody woke it for?)
                        let mut pc = self.pc();
                        pc.lapic.cur = k;
                        if pc.pending_interrupt().is_some() {
                            self.hints[k].store(true, SeqCst);
                        }
                    }
                }
                Exit::Shutdown => self.finish(End::Shutdown),
                Exit::Unsupported { rip, what } => self.finish(End::Unsupported { rip, what }),
            }
        }
    }

    /// A processor other than the first: it waits until a startup IPI starts it (in real mode, as on hardware), then
    /// the vCPU is made from the state it starts in, and run. Returns the vCPU, if it was started.
    pub fn run_ap<V: Vcpu<Isa = X86_64>>(
        &self,
        k: usize,
        make: impl FnOnce(ArchState) -> V,
    ) -> Option<V> {
        let state = loop {
            if self.stopped() {
                return None;
            }
            if self.is_paused() {
                // (not started: after a restore it waits for its startup IPI again)
                self.park(k, None);
                continue;
            }
            {
                let mut pc = self.pc();
                let l = &mut pc.lapic.v[k];
                l.init = false;
                if let Some(v) = l.sipi.take() {
                    let mut st = ArchState::default();
                    st.start_at(v);
                    break st;
                }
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
    fn with<R>(&mut self, f: impl FnOnce(&mut Pc) -> R) -> R {
        let mut pc = self.smp.pc();
        pc.lapic.cur = self.k;
        let r = f(&mut pc);
        self.smp.after(&mut pc, Some(self.k));
        r
    }
    /// (something of this processor's own interrupt state may have changed: it looks again)
    fn own(&mut self) {
        self.smp.hints[self.k].store(true, SeqCst);
    }
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, pa: u64, size: u32) -> u64 {
        self.with(|pc| pc.mmio_read(pa, size))
    }
    fn mmio_write(&mut self, pa: u64, size: u32, v: u64) {
        self.with(|pc| pc.mmio_write(pa, size, v));
        if (LAPIC_BASE..LAPIC_BASE + 0x1000).contains(&pa) {
            self.own();
        }
    }
    fn io_in(&mut self, port: u16, size: u32) -> u32 {
        self.with(|pc| pc.io_in(port, size))
    }
    fn io_out(&mut self, port: u16, size: u32, v: u32) {
        self.with(|pc| pc.io_out(port, size, v))
    }
    fn tsc(&mut self) -> u64 {
        // (as `Pc::tsc`, without the lock: it is read very often)
        let ns = (self.smp.clock)() - self.smp.boot_ns.load(SeqCst);
        (ns as u128 * tm_platform_pc::cpuid::TSC_HZ as u128 / 1_000_000_000) as u64
    }
    fn msr_read(&mut self, m: u32) -> Option<u64> {
        self.with(|pc| pc.msr_read(m))
    }
    fn msr_write(&mut self, m: u32, v: u64) -> Option<()> {
        let r = self.with(|pc| pc.msr_write(m, v));
        self.own();
        r
    }
    fn cr8_read(&mut self) -> u64 {
        self.with(|pc| pc.cr8_read())
    }
    fn cr8_write(&mut self, v: u64) {
        self.with(|pc| pc.cr8_write(v));
        self.own();
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.with(|pc| pc.cpuid(leaf, subleaf))
    }
    fn random(&mut self) -> u64 {
        self.with(|pc| pc.random())
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        if !self.smp.hints[self.k].load(SeqCst) {
            return None;
        }
        let mut pc = self.smp.pc();
        pc.lapic.cur = self.k;
        let p = pc.pending_interrupt();
        if p.is_none() {
            // (under the lock: whoever raises one next sets the hint after this)
            self.smp.hints[self.k].store(false, SeqCst);
        }
        p
    }
    fn acknowledge_interrupt(&mut self, v: u8) {
        self.with(|pc| pc.acknowledge_interrupt(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While paused the machine's clock stands still; resumed, it goes on from there, behind the host's by the pause.
    #[test]
    fn the_clock_stands_still_while_paused() {
        let host_ns = Arc::new(AtomicU64::new(1_000));
        let h = host_ns.clone();
        let time = PausableTime {
            host: Arc::new(move || h.load(SeqCst)),
            frozen: AtomicU64::new(0),
            behind: AtomicU64::new(0),
            last: AtomicU64::new(0),
        };
        assert_eq!(time.now(), 1_000);
        host_ns.store(1_500, SeqCst);
        time.freeze();
        host_ns.store(9_000, SeqCst);
        assert_eq!(time.now(), 1_500, "paused: the time stands");
        time.thaw();
        assert_eq!(time.now(), 1_500, "resumed where it stood");
        host_ns.store(9_250, SeqCst);
        assert_eq!(time.now(), 1_750, "then goes on with the host's clock");
        // a second pause adds to the first
        time.freeze();
        host_ns.store(20_000, SeqCst);
        time.thaw();
        host_ns.store(20_100, SeqCst);
        assert_eq!(time.now(), 1_850);
    }
}
