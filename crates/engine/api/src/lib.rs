//! The boundary between an execution engine and the rest of the machine.
//!
//! An engine is the replaceable part: how guest code is represented (translation unit, where guest state lives,
//! how memory accesses are checked, how code reaches V8) is entirely inside it. Everything else (the instruction
//! set's system semantics, the machine, the devices, the scheduling of vCPUs, the tests) is written against this boundary and
//! does not change when the engine does.
//!
//! The boundary follows from what a guest can observe, not from any engine:
//!
//! - CPU state crosses it only as the instruction set's state ([`Isa::State`]), and only when the vCPU is not inside
//!   [`Vcpu::run`]. While running, an engine owes nobody a precise state except at the points where the guest
//!   observes one (an exception or interrupt is delivered, a privileged instruction runs): there it fills a state and
//!   hands it to the instruction set's system semantics (`tm-cpu-<instruction set>`).
//! - Guest RAM is provided by the engine ([`Engine::new_ram`]) and reached by everyone else through [`PhysMem`],
//!   which tells the engine of their writes.
//! - Device memory, ports or system registers, time and interrupts come from the machine ([`Isa::Machine`], one
//!   handle per vCPU), each access passed on once and in order.
//! - A [`Kick`] must be honoured within a bounded amount of guest execution, at an instruction boundary.
//!
//! Everything is per vCPU, and nothing here depends on the instruction set: each one (`tm-cpu-x86_64`,
//! `tm-cpu-aarch64`) says what its state and its machine are by implementing [`Isa`].

use std::sync::Arc;

pub use tm_memory::{MapChange, PhysMem, Region, WriteObserver};

pub mod shared;

/// An instruction set, as the boundary sees it.
pub trait Isa: 'static {
    /// The architectural state of one processor, precise at an instruction boundary (it crosses between wasm modules
    /// as bytes: [`shared::state_bytes`]).
    type State: Clone + Send + serde::Serialize + serde::de::DeserializeOwned + 'static;
    /// What an engine needs from the machine while it runs a vCPU: the machine as that vCPU sees it (device memory,
    /// ports or system registers, time, interrupts). A handle may borrow the machine for the run (`'m`).
    type Machine<'m>: ?Sized;
}

/// A virtual CPU, numbered from 0 (also its initial APIC ID).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VcpuId(pub u32);

/// Why someone outside wants a running vCPU's attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KickReason {
    /// An interrupt may have become pending: ask the machine at the next instruction
    /// boundary where interrupts can be taken. `run` need not return.
    Interrupt,
    /// Return from [`Vcpu::run`] at the next instruction boundary.
    Stop,
}

/// A handle that any thread may use to get a vCPU's attention. The engine provides it, so that the engine chooses
/// where the request is stored and how its code looks at it.
pub trait Kick: Send + Sync {
    /// The request must take effect within a bounded amount of guest execution, whatever the guest is doing, and
    /// must not be lost if the vCPU is not running now.
    fn kick(&self, reason: KickReason);
}

/// Why [`Vcpu::run`] returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The processor waits for an interrupt (x86's HLT, AArch64's WFI) and none is deliverable, or is off until it is
    /// started: the caller waits, then runs the vCPU again.
    Halted,
    /// A [`KickReason::Stop`] was honoured.
    Stopped,
    /// The processor shut down (x86's triple fault).
    Shutdown,
    /// The engine met something it does not implement. An honest stop, never a silent approximation.
    /// (`pc`: where, as the instruction set's program counter)
    Unsupported { pc: u64, what: String },
    /// A system call, for an operating system outside the processor (a machine whose questions say
    /// `user_only`: the program product's kernel). The processor's state is as the instruction leaves it for the
    /// system: which call and its arguments are in its registers.
    Syscall,
    /// An exception, for an operating system outside the processor (as [`Exit::Syscall`]), instead of its
    /// delivery: `vector` its number in the instruction set, `code` its error code or syndrome (0: none), `addr` the
    /// address a page fault was for (0: none). The state is where the delivery would have taken it from.
    Exception { vector: u32, code: u64, addr: u64 },
}

impl Exit {
    /// The exit as a number, for a boundary between wasm modules (an engine that does not implement something says
    /// where and what in the shared place: [`shared`]).
    pub fn code(&self) -> u32 {
        match self {
            Exit::Halted => 0,
            Exit::Stopped => 1,
            Exit::Shutdown => 2,
            Exit::Unsupported { .. } => 3,
            Exit::Syscall => 4,
            Exit::Exception { .. } => 5,
        }
    }
    /// The exit of `code` (`unsupported`: where and what, for code 3; `exception`: its vector, code and address, for
    /// code 5).
    pub fn from_code(
        code: u32,
        unsupported: impl FnOnce() -> (u64, String),
        exception: impl FnOnce() -> (u32, u64, u64),
    ) -> Exit {
        match code {
            0 => Exit::Halted,
            1 => Exit::Stopped,
            2 => Exit::Shutdown,
            4 => Exit::Syscall,
            5 => {
                let (vector, code, addr) = exception();
                Exit::Exception { vector, code, addr }
            }
            _ => {
                let (pc, what) = unsupported();
                Exit::Unsupported { pc, what }
            }
        }
    }
}

/// One virtual CPU as an engine runs it. It lives on one host thread.
pub trait Vcpu {
    type Isa: Isa;

    fn id(&self) -> VcpuId;

    /// Execute guest code until an [`Exit`]. Interrupts that become deliverable are taken inside.
    fn run(&mut self, machine: &mut <Self::Isa as Isa>::Machine<'_>) -> Exit;

    /// The architectural state, precise at an instruction boundary. Only called between runs.
    fn state(&mut self) -> <Self::Isa as Isa>::State;
    /// Replace the architectural state (boot, reset, tests). Only called between runs. The engine drops whatever
    /// it derived from the old state.
    fn set_state(&mut self, state: &<Self::Isa as Isa>::State);

    fn kicker(&self) -> Arc<dyn Kick>;
}

/// An execution engine: one way of representing and running guest code of one instruction set.
pub trait Engine {
    type Isa: Isa;
    type Vcpu: Vcpu<Isa = Self::Isa>;

    /// A short name, for logs.
    fn name(&self) -> &'static str;

    /// Guest RAM of `bytes` bytes. The engine provides it, because where the bytes live is the engine's business:
    /// its code must be able to reach them (translated wasm code can only address its own linear memory), and it may
    /// want to choose their placement. The engine also hears, through the port it returns, of every write that others
    /// (devices, the boot loader) make to the RAM. Called once, before any vCPU is created.
    ///
    /// The map of guest-physical addresses to the store changes while the machine runs: the machine places, moves
    /// and removes regions of the store (a display's frame buffer follows its PCI BAR; `PhysMem::map`, `unmap`). An
    /// engine that keeps translations of guest-physical addresses (a TLB of host pointers) drops them when
    /// `PhysMem::generation` changes; the machine makes every vCPU look (a kick) after a change. What was at the old
    /// and new addresses is reported to the engine as written. Every engine keeps this promise.
    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem;

    /// A vCPU in the given state, executing in `mem` (the port returned by `new_ram`).
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, state: <Self::Isa as Isa>::State) -> Self::Vcpu;
}
