//! Several processors, each on its own thread, against one machine.
//!
//! The machine is behind one lock; a processor reaches it through its [`Port`]. An interrupt raised for another
//! processor (an IPI, a device interrupt routed to it, its timer) reaches that processor through a hint word and
//! its [`Kick`]. The devices are looked at by whoever calls [`Smp::poll`] periodically (a thread of its own), so
//! a processor that runs is never stopped only to look at them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use tm_engine_api::{Exit, Kick, KickReason, Vcpu};
use tm_isa_x86_64::Platform;
use tm_isa_x86_64::arch::{ArchState, rflags};
use tm_memory::PhysMem;
use tm_platform_pc::apic::LAPIC_BASE;
use tm_platform_pc::{Pc, PowerRequest, boot};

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
    /// the machine's clock and the time it was started at: the time-stamp counter without the machine's lock
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    boot_ns: u64,
}

impl Smp {
    pub fn new(pc: Pc, cpus: usize) -> Smp {
        Smp {
            clock: pc.clock.clone(),
            boot_ns: pc.boot_host_ns,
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
        let woken = std::mem::take(&mut pc.lapic.woken);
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
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(SeqCst)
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

    /// Run processor `k` until the run ends.
    pub fn run<V: Vcpu + ?Sized>(&self, k: usize, vcpu: &mut V) {
        self.kickers.lock().unwrap()[k] = Some(vcpu.kicker());
        let mut port = Port { smp: self, k };
        while !self.stopped() {
            match vcpu.run(&mut port) {
                Exit::Stopped => {}
                Exit::Halted => {
                    if vcpu.state().rflags & rflags::IF == 0 {
                        // nothing wakes it; the machine goes on unless no processor is left
                        let dead = self.dead.fetch_or(1 << k, SeqCst) | 1 << k;
                        if dead.count_ones() as usize == self.cpus {
                            self.finish(End::Dead {
                                rip: vcpu.state().rip,
                            });
                        }
                        while !self.stopped() {
                            self.sleep(k, MAX_IDLE);
                        }
                        break;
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

    /// A processor other than the first: wait in the firmware until the operating system starts it (the ACPI
    /// wakeup mailbox), then make the vCPU from the state it starts in and run it.
    /// Returns the vCPU, if it was started.
    pub fn run_ap<V: Vcpu>(
        &self,
        k: usize,
        mem: &PhysMem,
        make: impl FnOnce(ArchState) -> V,
    ) -> Option<V> {
        let vector = loop {
            if self.stopped() {
                return None;
            }
            if let Some(v) = boot::ap_wakeup(mem, k as u32) {
                break v;
            }
            self.sleep(k, Duration::from_micros(200));
        };
        let mut vcpu = make(boot::ap_start(vector));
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
        let ns = (self.smp.clock)() - self.smp.boot_ns;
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
