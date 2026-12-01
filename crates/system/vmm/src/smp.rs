//! Several processors, each on its own thread, against one machine, of any kind ([`Machine`]).
//!
//! The machine is behind one lock; a processor reaches it through its view of the machine ([`Machine::with_port`]),
//! seated here ([`Seat`]). An interrupt raised for another processor (an IPI, a device interrupt routed to it, its
//! timer) reaches that processor through a hint word and its [`Kick`]. The devices are looked at by whoever calls
//! [`Smp::poll`] periodically (a thread of its own), so a processor that runs is never stopped only to look at them.
//!
//! The machine can be paused: every processor stops at its next instruction boundary and waits, and the machine's
//! clock stands still until it is resumed, so the guest sees no time pass (as QEMU's `stop` and `cont`).
//!
//! A paused machine can be saved (Suspend): each processor leaves its state when it stops; once all have, and the
//! thread that serves the disks holds no request, the machine's state is taken and the machine frozen (nothing from
//! outside changes it until it stops). A saved state is taken onto a machine built anew before its processors run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::time::Duration;

use tm_engine_api::{Exit, Kick, KickReason, Vcpu};
use tm_machine::{Clock, Cpu, Locked, Machine, PowerRequest, Seat, State};

use crate::End;
use crate::time::PausableTime;

/// The longest a halted processor sleeps before it looks again.
const MAX_IDLE: Duration = Duration::from_millis(10);
/// A halted processor sleeps in pieces of this, between which its thread may be given back to its host
/// ([`Smp::run_some`]).
const IDLE_PIECE: Duration = Duration::from_millis(1);

/// What one thread writes often and others read or write too: alone on its cache lines. (Side by side, a store by
/// one processor makes the others' next read of the line wait: the per-processor words, and the words every taking
/// of the machine's lock writes beside what every processor reads at every turn of its dispatcher.)
#[repr(align(128))]
struct Apart<T>(T);

impl<T> std::ops::Deref for Apart<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

pub struct Smp<M: Machine> {
    machine: Apart<Mutex<M>>,
    /// the machine's lock is held (set by the holder: a waiter looks at this word, not at the lock)
    held: Apart<AtomicBool>,
    cpus: usize,
    /// per processor: an interrupt may be deliverable (set under the machine's lock by whoever raises one; cleared
    /// by the processor when it has looked and found none)
    hints: Vec<Apart<AtomicBool>>,
    kickers: Mutex<Vec<Option<Arc<dyn Kick>>>>,
    /// per processor: something happened while it sleeps (halted, or waiting to be started)
    wake: Vec<Apart<(Mutex<bool>, Condvar)>>,
    stop: Apart<AtomicBool>,
    end: Mutex<Option<End>>,
    /// processors halted so that only a start wakes them (bit per processor): when all are, the machine ends
    dormant: Apart<AtomicU64>,
    /// per processor: a start was asked for it while it ran (it stops to take it)
    start: Vec<Apart<AtomicBool>>,
    /// the machine's clock and the time it was started at: for the processors' counters, without the machine's lock
    clock: Clock,
    boot_ns: AtomicU64,
    /// per processor, while the machine is paused: its state once it stopped (none inside: it waits for a start);
    /// none: it has not stopped yet
    parked: Vec<Mutex<Option<Option<State<M>>>>>,
    /// the thread that serves the disks holds requests it took and has not completed
    pub io_busy: AtomicBool,
    /// the generation of the guest-physical map the processors were last told about
    map_told: Apart<AtomicU64>,
    /// the machine is paused: the processors wait on `resumed`
    paused: Mutex<bool>,
    resumed: Condvar,
    time: Arc<PausableTime>,
    /// per processor: its state when its vCPU last came out, for diagnosis
    last: Vec<Mutex<String>>,
}

impl<M: Machine> Smp<M> {
    pub fn new(mut machine: M, cpus: usize) -> Smp<M> {
        // every reader of the machine's time (the devices, the processors' counters) goes through the pausable clock
        let time = Arc::new(PausableTime::new(machine.clock()));
        let reader = time.clone();
        machine.set_clock(Arc::new(move || reader.now()));
        Smp {
            time,
            paused: Mutex::new(false),
            resumed: Condvar::new(),
            clock: machine.clock(),
            boot_ns: AtomicU64::new(machine.boot_ns()),
            parked: (0..cpus).map(|_| Mutex::new(None)).collect(),
            last: (0..cpus).map(|_| Mutex::new(String::new())).collect(),
            io_busy: AtomicBool::new(false),
            machine: Apart(Mutex::new(machine)),
            held: Apart(AtomicBool::new(false)),
            cpus,
            hints: (0..cpus).map(|_| Apart(AtomicBool::new(true))).collect(),
            kickers: Mutex::new(vec![None; cpus]),
            wake: (0..cpus)
                .map(|_| Apart((Mutex::new(false), Condvar::new())))
                .collect(),
            stop: Apart(AtomicBool::new(false)),
            end: Mutex::new(None),
            dormant: Apart(AtomicU64::new(0)),
            start: (0..cpus).map(|_| Apart(AtomicBool::new(false))).collect(),
            map_told: Apart(AtomicU64::new(0)),
        }
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    /// The machine (one lock for the whole machine). A thread that sleeps on a lock is woken tens of microseconds
    /// after it is free (a Go build at 16 processors: a quarter of 36 M takings waited, 49 microseconds each on
    /// average): a waiter first looks for a while at the word the holder sets, without touching the lock, and sleeps
    /// only if it stays held.
    pub fn machine(&self) -> Locked<'_, M> {
        let take = || match self.machine.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Poisoned(e)) => panic!("the machine's lock: {e}"),
        };
        if let Some(g) = take() {
            return Locked::new(g, &self.held);
        }
        for _ in 0..64 {
            let mut n = 0u32;
            while self.held.load(Relaxed) && n < 1024 {
                std::hint::spin_loop();
                n += 1;
            }
            if let Some(g) = take() {
                return Locked::new(g, &self.held);
            }
            // (taken, though the word said free: the holder is between the two)
            for _ in 0..64 {
                std::hint::black_box(self.held.load(Relaxed));
            }
        }
        Locked::new(self.machine.lock().unwrap(), &self.held)
    }

    fn notify(&self, k: usize) {
        let (flag, cv) = &*self.wake[k];
        *flag.lock().unwrap() = true;
        cv.notify_all();
    }

    /// After anything was done to the machine under its lock by processor `me` (or by nobody): pass on the
    /// interrupts raised for processors, and a request to power off or reset.
    fn after(&self, m: &mut M, me: Option<usize>) {
        // the guest-physical map changed: every processor looks (its engine drops what it translated from the map)
        // (read first: every processor comes here after every access to the machine, and a store would make the
        // word's line travel between them)
        let map = m.mem().generation();
        if self.map_told.load(SeqCst) != map && self.map_told.swap(map, SeqCst) != map {
            for kick in self.kickers.lock().unwrap().iter().flatten() {
                kick.kick(KickReason::Interrupt);
            }
        }
        let woken = m.take_woken();
        if woken != 0 {
            let kickers = self.kickers.lock().unwrap();
            for k in (0..self.cpus).filter(|k| woken >> k & 1 != 0) {
                self.hints[k].store(true, SeqCst);
                // (a start changes the processor's state: it stops to take it)
                let start = m.must_stop(k);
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
        match m.power() {
            Some(PowerRequest::Off) => self.finish(End::PowerOff),
            Some(PowerRequest::Reset) => self.finish(End::Reset),
            None => {}
        }
    }

    /// Do something to the machine from outside the processors (a device's thread), then pass on the interrupts it
    /// raised.
    pub fn with_machine<R>(&self, f: impl FnOnce(&mut M) -> R) -> R {
        let mut m = self.machine();
        let r = f(&mut m);
        m.settle();
        self.after(&mut m, None);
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
    pub fn try_save(&self) -> Result<Option<Vec<u8>>, String> {
        if !self.is_paused() {
            return Ok(None);
        }
        let mut cpus = Vec::with_capacity(self.cpus);
        for p in &self.parked {
            let Some(state) = p.lock().unwrap().clone() else {
                return Ok(None);
            };
            cpus.push(state);
        }
        let mut m = self.machine();
        if self.io_busy.load(SeqCst) || m.io_waiting() || !m.prepare_save()? {
            return Ok(None);
        }
        let saved = m.save(&cpus);
        m.set_frozen(true);
        Ok(Some(saved))
    }

    /// The saving was given up: the machine takes input again (resume it to run).
    pub fn unfreeze(&self) {
        self.machine().set_frozen(false);
    }

    /// Take a saved state onto this machine, built anew from the same configuration, before its processors run.
    /// Returns the processors' states, for their vCPUs (none: the processor waits for a start).
    pub fn restore(&self, saved: M::Saved) -> Result<Vec<Option<State<M>>>, String> {
        let mut m = self.machine();
        let cpus = m.restore(saved)?;
        self.boot_ns.store(m.boot_ns(), SeqCst);
        // (every processor looks for an interrupt the restored machine holds for it)
        for h in &self.hints {
            h.store(true, SeqCst);
        }
        Ok(cpus)
    }

    /// Stop here while the machine is paused, leaving the processor's state for a save.
    fn park(&self, k: usize, state: Option<State<M>>) {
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
                "cpu {k} last out: {}; hint {}; dormant {}\n",
                l.lock().unwrap(),
                self.hints[k].load(SeqCst),
                self.dormant.load(SeqCst) >> k & 1
            );
        }
        s + &self.machine().describe()
    }

    /// Why the run ended (once every processor's thread has returned).
    pub fn end(&self) -> End {
        self.end.lock().unwrap().clone().unwrap_or(End::Interrupted)
    }

    /// Look at the devices: timers, the console. To be called every millisecond or so.
    pub fn poll(&self) {
        let mut m = self.machine();
        m.poll();
        self.after(&mut m, None);
    }

    /// True: woken; false: the time passed.
    fn sleep(&self, k: usize, at_most: Duration) -> bool {
        let (flag, cv) = &*self.wake[k];
        let mut woken = flag.lock().unwrap();
        if !*woken {
            woken = cv.wait_timeout(woken, at_most).unwrap().0;
        }
        std::mem::take(&mut *woken)
    }

    /// Run processor `k` until the run ends.
    pub fn run<V: Vcpu<Isa = M::Isa> + ?Sized>(&self, k: usize, vcpu: &mut V) {
        self.run_some(k, vcpu, &mut || false);
    }

    /// Run processor `k` until the run ends (true) or, whenever the vCPU comes back from running or a piece of a
    /// halted processor's sleep ends, `pause` says to give the thread back to its host (false: the caller comes
    /// back with the same vCPU). (A browser's thread is handed what other threads send it, as the modules the threads
    /// that compile ahead made, only between two calls into the module.)
    pub fn run_some<V: Vcpu<Isa = M::Isa> + ?Sized>(
        &self,
        k: usize,
        vcpu: &mut V,
        pause: &mut dyn FnMut() -> bool,
    ) -> bool {
        self.kickers.lock().unwrap()[k] = Some(vcpu.kicker());
        while !self.stopped() {
            if pause() {
                return false;
            }
            if self.is_paused() {
                self.park(k, Some(vcpu.state()));
                continue;
            }
            // a start asked for it while it ran (x86's INIT or startup IPI)
            if self.start[k].swap(false, SeqCst) {
                let st = vcpu.state();
                if let Some(st) = self.machine().take_start(k, Some(&st)) {
                    vcpu.set_state(&st);
                }
            }
            let st = vcpu.state();
            if M::dormant(&st) {
                if !self.dormant_until_started(k, vcpu, st, pause) {
                    return false;
                }
                continue;
            }
            let exit = M::with_port(Cpu { seat: self, k }, |port| vcpu.run(port));
            {
                let st = vcpu.state();
                *self.last[k].lock().unwrap() = format!("{} {exit:?}", M::describe_cpu(&st));
            }
            match exit {
                Exit::Stopped => {}
                Exit::Halted => {
                    if M::dormant(&vcpu.state()) {
                        continue;
                    }
                    // until an interrupt is raised for it or its own timer is due
                    let wait = {
                        let mut m = self.machine();
                        let idle = m.idle(k);
                        self.after(&mut m, Some(k));
                        if idle.up || self.hints[k].load(SeqCst) {
                            Duration::ZERO
                        } else {
                            idle.next_ns.map_or(MAX_IDLE, |n| {
                                Duration::from_nanos(n.saturating_sub(idle.now)).min(MAX_IDLE)
                            })
                        }
                    };
                    let mut left = wait;
                    while !left.is_zero() {
                        let piece = left.min(IDLE_PIECE);
                        if self.sleep(k, piece) {
                            break;
                        }
                        left -= piece;
                        if pause() {
                            // (it looks again when it comes back)
                            self.hints[k].store(true, SeqCst);
                            return false;
                        }
                    }
                    // (it looks again: an interrupt may have come that nobody woke it for)
                    self.hints[k].store(true, SeqCst);
                }
                Exit::Shutdown => self.finish(End::Shutdown),
                Exit::Unsupported { pc, what } => self.finish(End::Unsupported { pc, what }),
                // (a machine runs its operating system on the processor: its questions do not say `user_only`)
                Exit::Syscall | Exit::Exception { .. } => self.finish(End::Unsupported {
                    pc: 0,
                    what: format!(
                        "{exit:?}: an exit for an operating system outside the processor"
                    ),
                }),
            }
        }
        true
    }

    /// The processor is halted so that only a start wakes it (firmware parks the other processors that way, an
    /// operating system turns them off): until one comes. The machine ends when every processor is so.
    /// False: `pause` asked for the thread before a start came (it is dormant still).
    fn dormant_until_started<V: Vcpu<Isa = M::Isa> + ?Sized>(
        &self,
        k: usize,
        vcpu: &mut V,
        st: State<M>,
        pause: &mut dyn FnMut() -> bool,
    ) -> bool {
        let all = self.dormant.fetch_or(1 << k, SeqCst) | 1 << k;
        if all.count_ones() as usize == self.cpus {
            self.finish(End::Dead { pc: M::pc(&st) });
        }
        while !self.stopped() {
            if self.is_paused() {
                self.park(k, Some(st.clone()));
                continue;
            }
            self.start[k].store(false, SeqCst);
            if let Some(new) = self.machine().take_start(k, Some(&st)) {
                vcpu.set_state(&new);
                break;
            }
            self.sleep(k, IDLE_PIECE);
            if pause() {
                return false;
            }
        }
        self.dormant.fetch_and(!(1 << k), SeqCst);
        true
    }

    /// A processor other than the first: it waits until it is started, then the vCPU is made from the state it
    /// starts in, and run. Returns the vCPU, if it was started.
    pub fn run_ap<V: Vcpu<Isa = M::Isa>>(
        &self,
        k: usize,
        make: impl FnOnce(State<M>) -> V,
    ) -> Option<V> {
        let mut vcpu = make(self.ap_start(k)?);
        self.run(k, &mut vcpu);
        Some(vcpu)
    }

    /// A processor other than the first: wait until it is started; the state it starts in (none: the run ended
    /// first).
    pub fn ap_start(&self, k: usize) -> Option<State<M>> {
        loop {
            if self.stopped() {
                return None;
            }
            if self.is_paused() {
                // (not started: after a restore it waits for its start again)
                self.park(k, None);
                continue;
            }
            self.start[k].store(false, SeqCst);
            if let Some(st) = self.machine().take_start(k, None) {
                return Some(st);
            }
            self.sleep(k, MAX_IDLE);
        }
    }
}

impl<M: Machine> Seat<M> for Smp<M> {
    fn with(&self, k: usize, f: &mut dyn FnMut(&mut M)) {
        let mut m = self.machine();
        f(&mut m);
        self.after(&mut m, Some(k));
    }
    fn lock(&self) -> Locked<'_, M> {
        self.machine()
    }
    fn hint(&self, k: usize) -> &AtomicBool {
        &self.hints[k]
    }
    fn now_ns(&self) -> u64 {
        (self.clock)()
    }
    fn boot_ns(&self) -> u64 {
        self.boot_ns.load(SeqCst)
    }
}
