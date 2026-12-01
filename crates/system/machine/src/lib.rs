//! A machine, as everything that runs one sees it, whatever its kind (`platform/<kind>` implements it): the
//! scheduler ([`Machine`]: time, interrupts raised for processors, processors started and halted, power requests,
//! Suspend), a processor ([`Cpu`]: its view of the machine, through the scheduler), and the thread that holds the
//! machine's files ([`Files`]).

pub mod bootorder;
pub mod config;
// (the PCI bus, its ECAM window, the INTx lines and the device tree are the devices' common parts: tm-devices)
pub use tm_devices::{ecam, fdt, intx, pci};
pub mod info;
pub mod smbios;
pub mod state;

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard};

pub use config::{Boot, BootKind, Build, Config, Host, Nic, Screen, VULKAN_POOL};
use tm_devices::CdJob;
use tm_devices::virtio::VirtioGpu;
use tm_devices::virtio::{self, Done};
use tm_engine_api::Isa;
use tm_memory::PhysMem;

/// A clock in nanoseconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub type State<M> = <<M as Machine>::Isa as Isa>::State;
pub type Port<'m, M> = <<M as Machine>::Isa as Isa>::Machine<'m>;

/// What the guest asked of the machine as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerRequest {
    Off,
    Reset,
}

/// A halted processor's wait, as the machine sees it.
#[derive(Clone, Copy, Debug)]
pub struct Idle {
    /// an interrupt is pending for it already
    pub up: bool,
    /// when its own timer is due (machine time, ns), if it has one set
    pub next_ns: Option<u64>,
    /// the machine's time now
    pub now: u64,
}

/// A machine kind.
pub trait Machine: Send + 'static {
    type Isa: Isa;
    /// a machine's state as saved (Suspend), read back
    type Saved;

    /// The clock the machine's devices and processors read; the scheduler replaces it with one that stands still
    /// while the machine is paused.
    fn clock(&self) -> Clock;
    fn set_clock(&mut self, clock: Clock);
    /// The machine's time it was started at (its clock's reading).
    fn boot_ns(&self) -> u64;
    fn mem(&self) -> &PhysMem;

    /// The processors an interrupt (or a start) was raised for since this was last asked: bit per processor.
    fn take_woken(&mut self) -> u64;
    /// Processor `k` must stop running to take a start (x86's INIT or startup IPI).
    fn must_stop(&self, k: usize) -> bool;
    /// What the guest asked of the machine as a whole, if anything.
    fn power(&self) -> Option<PowerRequest>;
    /// After something outside the processors changed the machine (a device's thread): note the interrupts it
    /// raised for processors (in what [`Machine::take_woken`] gives).
    fn settle(&mut self) {}

    /// A start asked for processor `k`, taken: the state it starts in. `st`: its state now (none: its vCPU is not
    /// made yet, it has never run).
    fn take_start(&mut self, k: usize, st: Option<&State<Self>>) -> Option<State<Self>>;
    /// The processor is halted so that only a start wakes it (x86: waiting for a startup IPI, or halted with
    /// interrupts off; AArch64: turned off).
    fn dormant(st: &State<Self>) -> bool;
    /// The processor's program counter (for a report).
    fn pc(st: &State<Self>) -> u64;
    /// One line of the processor's state, for diagnosis.
    fn describe_cpu(st: &State<Self>) -> String;
    /// Processor `k` halted: is an interrupt pending for it, and when is its timer due.
    fn idle(&mut self, k: usize) -> Idle;

    /// Look at the devices: timers, the console.
    fn poll(&mut self);
    /// The interrupt controllers and the devices as they stand, for diagnosis.
    fn describe(&mut self) -> String;

    /// A device holds a request the files thread has not taken yet (the state is not taken meanwhile).
    fn io_waiting(&self) -> bool;
    /// What lives outside the machine's state is saved apart first (a VirGL GPU's renderer's contents, in the GPU
    /// worker): true once it is, false while it is not yet (asked again), or why it cannot be.
    fn prepare_save(&mut self) -> Result<bool, String> {
        Ok(true)
    }
    /// The machine's state with its processors' (none: the processor waits for a start).
    fn save(&mut self, cpus: &[Option<State<Self>>]) -> Vec<u8>;
    /// Frozen: nothing from outside changes the machine (while its state is saved).
    fn set_frozen(&mut self, frozen: bool);
    /// Take a saved state onto this machine, built anew from the same configuration; the processors' states.
    fn restore(&mut self, saved: Self::Saved) -> Result<Vec<Option<State<Self>>>, String>;
    /// A saved state, read back.
    fn decode(bytes: &[u8]) -> Result<Self::Saved, String>;

    /// Run `f` with processor `k`'s view of the machine (what its engine reaches the machine through).
    fn with_port<R>(cpu: Cpu<'_, Self>, f: impl FnOnce(&mut Port<'_, Self>) -> R) -> R;
}

/// What a processor reaches through its scheduler (implemented by the scheduler).
pub trait Seat<M: ?Sized> {
    /// Do `f` to the machine under its lock, as processor `k`, then pass on what it raised.
    fn with(&self, k: usize, f: &mut dyn FnMut(&mut M));
    /// The machine, locked, nothing passed on afterwards.
    fn lock(&self) -> Locked<'_, M>;
    /// Processor `k`'s hint: an interrupt may be deliverable to it (set by whoever raises one).
    fn hint(&self, k: usize) -> &AtomicBool;
    /// The machine's time now (without its lock), and the time it was started at.
    fn now_ns(&self) -> u64;
    fn boot_ns(&self) -> u64;
}

/// The machine under its lock, and the word that says it is held: whoever waits for the lock looks at the word
/// rather than at the lock (see the scheduler's `Smp::machine`).
pub struct Locked<'a, M: ?Sized> {
    guard: MutexGuard<'a, M>,
    held: &'a AtomicBool,
}

impl<'a, M: ?Sized> Locked<'a, M> {
    /// The lock taken: the word is set.
    pub fn new(guard: MutexGuard<'a, M>, held: &'a AtomicBool) -> Locked<'a, M> {
        held.store(true, Ordering::Relaxed);
        Locked { guard, held }
    }
}

impl<M: ?Sized> std::ops::Deref for Locked<'_, M> {
    type Target = M;
    fn deref(&self) -> &M {
        &self.guard
    }
}

impl<M: ?Sized> std::ops::DerefMut for Locked<'_, M> {
    fn deref_mut(&mut self) -> &mut M {
        &mut self.guard
    }
}

impl<M: ?Sized> Drop for Locked<'_, M> {
    fn drop(&mut self) {
        self.held.store(false, Ordering::Relaxed);
    }
}

/// One processor's seat at the machine: how its view of the machine ([`Machine::with_port`]) reaches it.
pub struct Cpu<'a, M: ?Sized> {
    pub seat: &'a dyn Seat<M>,
    pub k: usize,
}

impl<M: ?Sized> Cpu<'_, M> {
    /// Do `f` to the machine under its lock, as this processor, then pass on what it raised.
    pub fn with<R>(&mut self, f: impl FnOnce(&mut M, usize) -> R) -> R {
        let (mut f, mut r, k) = (Some(f), None, self.k);
        self.seat
            .with(k, &mut |m| r = Some((f.take().unwrap())(m, k)));
        r.unwrap()
    }
    /// Something of this processor's own interrupt state may have changed: it looks again.
    pub fn own(&self) {
        self.seat
            .hint(self.k)
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    /// An interrupt may be deliverable to this processor.
    pub fn hinted(&self) -> bool {
        self.seat
            .hint(self.k)
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    /// None is deliverable (to be said under the machine's lock: whoever raises one next sets the hint after it).
    pub fn unhint(&self) {
        self.seat
            .hint(self.k)
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
    /// The time since the machine started (ns), without its lock.
    pub fn uptime_ns(&self) -> u64 {
        self.seat.now_ns().saturating_sub(self.seat.boot_ns())
    }
}

/// The machine as the files thread sees it: the requests its disks and CD/DVD drives hold, their completion, and
/// what the guest wrote to the firmware's variable store.
pub trait Files {
    /// The requests the guest made of the first `disks` disks, taken (held until completed).
    fn take_disk_requests(&mut self, disks: usize) -> Vec<Vec<virtio::Request>>;
    /// A read of a CD/DVD drive, as the machine's controller has it.
    type Cd: CdJob;
    /// The reads of the CD/DVD drives, taken.
    fn take_cd_reads(&mut self) -> Vec<Self::Cd>;
    /// Requests that were run: put into the used rings, the guest interrupted.
    fn complete(&mut self, disks: &[Vec<Done>], cds: &[<Self::Cd as CdJob>::Done]);
    /// The blocks of the variable store the guest changed since this was last asked.
    fn take_vars_dirty(&mut self) -> Vec<(usize, Vec<u8>)>;
}

/// What the machine shows: the pixels' place and form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    /// bytes from one line to the next
    pub stride: u32,
    /// the address of the first shown pixel: in the guest's memory if `in_guest` (an offset there), otherwise in the
    /// VM's own memory
    pub at: u64,
    /// the pixels are in the guest's memory (the store: a frame buffer in VRAM), not in the VM's memory (a device's
    /// own copy)
    pub in_guest: bool,
    /// the screen is on the GPU worker's canvas (a VirGL GPU showing one of the renderer's resources): no pixels here
    pub on_gpu: bool,
}

/// The running machine as the user's side reaches it: the terminal, the screen, the keyboard and the pointer, the
/// power button, the network cards. (While the machine is frozen, input is dropped.)
pub trait Front {
    /// The terminal's size (the virtio console's).
    fn console_size(&mut self, cols: u16, rows: u16);
    /// The size the page would like the screen to be.
    fn prefer_screen(&mut self, width: u32, height: u32);
    fn screen(&self) -> Option<Shown>;
    /// The guest uses the tablet (absolute pointer).
    fn tablet_in_use(&mut self) -> bool;
    fn gpu(&self) -> Option<&VirtioGpu>;
    /// The pointer at (`x`, `y`) in the screen's pixels, with these buttons (bit 0 left, 1 right, 2 middle).
    fn pointer(&mut self, x: i32, y: i32, buttons: u32);
    /// The pointer moved by (`dx`, `dy`) with these buttons (a mouse, where the machine kind has one).
    fn mouse(&mut self, _dx: i32, _dy: i32, _buttons: u32) {}
    /// The wheel turned `steps` (positive: toward the user).
    fn wheel(&mut self, steps: i32);
    /// A key (scan code set 1 bytes): false if the guest is not ready for it (offered again later).
    fn key(&mut self, bytes: &[u8]) -> bool;
    fn power_button(&mut self);
    /// A break on the serial line, then `key`: a Magic SysRq request to the guest's serial console (for diagnosis).
    fn sysrq(&mut self, key: u8);
    /// The next frame card `k` sent.
    fn nic_take(&mut self, k: usize) -> Option<Vec<u8>>;
    /// A frame for card `k`.
    fn nic_receive(&mut self, k: usize, frame: &[u8]);
}
