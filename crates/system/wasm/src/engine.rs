//! The engine, as the machine reaches it in the browser: its own wasm module on the same guest memory (the "engine"
//! imports: `crates/engine/wasm`). The machine's port on the guest's memory tells the engine of the devices' writes
//! and of changes of the map, which the engine's port then makes too; a vCPU's state crosses as bytes in the shared
//! place of the guest's memory (`tm_engine_api::shared`); the engine asks the machine's questions through this
//! module's `tm_m_*` exports, which the page put into the engine's table, for the vCPU this thread runs.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use tm_engine_api::{
    Exit, Kick, KickReason, MapChange, PhysMem, Region, VcpuId, WriteObserver, shared,
};
use tm_memory::guest;

use crate::platform::Machine;

type Isa = <Machine as tm_machine::Machine>::Isa;
type State = <Isa as tm_engine_api::Isa>::State;

#[link(wasm_import_module = "engine")]
unsafe extern "C" {
    fn tm_engine_region(guest: u64, len: u64, offset: u64);
    fn tm_engine_make(cpus: u32, backing: u64, user_only: u32) -> u64;
    fn tm_engine_change(kind: u32, a: u64, b: u64, c: u64) -> u32;
    fn tm_engine_written(addr: u64, len: u64);
    fn tm_vcpu_make(k: u32, len: u32) -> u32;
    fn tm_vcpu_run() -> u32;
    fn tm_vcpu_state() -> u32;
    fn tm_vcpu_set_state(len: u32) -> u32;
    fn tm_vcpu_kick(k: u32, reason: u32);
    fn tm_vcpu_inbox() -> u32;
}

/// Where the store of guest memory starts in the guest's memory: at its start (as the engine's module has it).
pub const STORE_AT: u64 = 0;

/// The engine's module, made for a machine of `cpus` processors.
pub struct Engine {
    cpus: u32,
}

impl Engine {
    pub fn new(cpus: usize) -> Engine {
        Engine { cpus: cpus as u32 }
    }
}

/// Where the shared place is in the guest's memory (the engine says when it is made).
static SHARED_AT: AtomicU64 = AtomicU64::new(0);

fn shared_of(k: u32) -> u64 {
    SHARED_AT.load(Relaxed) + k as u64 * shared::BYTES
}

impl tm_engine_api::Engine for Engine {
    type Isa = Isa;
    type Vcpu = Vcpu;

    fn name(&self) -> &'static str {
        "translate"
    }

    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem {
        for r in &regions {
            unsafe { tm_engine_region(r.guest, r.len, r.offset) };
        }
        // (the guest's operating system is inside the processors: not user_only)
        SHARED_AT.store(unsafe { tm_engine_make(self.cpus, bytes, 0) }, Relaxed);
        PhysMem::in_guest_memory(STORE_AT, bytes, regions, Some(Arc::new(Told)))
    }

    /// (On the thread that will run the vCPU: the engine keeps it there.)
    fn new_vcpu(&self, id: VcpuId, _mem: PhysMem, state: State) -> Vcpu {
        let len = put_state(id.0, &state);
        assert_ne!(
            unsafe { tm_vcpu_make(id.0, len) },
            0,
            "the engine took the state"
        );
        Vcpu { k: id.0 }
    }
}

/// The machine's port tells the engine what the devices wrote and how the map changed.
struct Told;

impl WriteObserver for Told {
    fn written(&self, addr: u64, len: u64) {
        unsafe { tm_engine_written(addr, len) }
    }
    fn map_changed(&self, change: MapChange) {
        let (kind, a, b, c) = match change {
            MapChange::Map(r) => (0, r.guest, r.len, r.offset),
            MapChange::Unmap(offset) => (1, offset, 0, 0),
            MapChange::Place(r) => (2, r.guest, r.len, r.offset),
            MapChange::Remove(guest) => (3, guest, 0, 0),
        };
        let applied = unsafe { tm_engine_change(kind, a, b, c) };
        assert_ne!(
            applied, 0,
            "the engine's map follows the machine's ({change:?})"
        );
    }
}

/// The vCPU this thread runs, in the engine's module.
pub struct Vcpu {
    k: u32,
}

thread_local! {
    /// The machine as this thread's processor sees it, while its vCPU runs (the engine's questions come to the
    /// `tm_m_*` exports meanwhile).
    static PORT: Cell<Option<*mut <Isa as tm_engine_api::Isa>::Machine<'static>>> = const { Cell::new(None) };
    static RUNNING: Cell<u32> = const { Cell::new(0) };
}

impl tm_engine_api::Vcpu for Vcpu {
    type Isa = Isa;

    fn id(&self) -> VcpuId {
        VcpuId(self.k)
    }

    fn run(&mut self, machine: &mut <Isa as tm_engine_api::Isa>::Machine<'_>) -> Exit {
        // SAFETY: the port is used only by the questions that come while the engine runs, inside this call
        let port: *mut <Isa as tm_engine_api::Isa>::Machine<'static> =
            unsafe { std::mem::transmute(machine) };
        PORT.set(Some(port));
        RUNNING.set(self.k);
        let code = unsafe { tm_vcpu_run() };
        PORT.set(None);
        Exit::from_code(
            code,
            || {
                let at = shared_of(self.k);
                let pc = guest::tm_guest_get64(at + shared::PC);
                let len =
                    (guest::tm_guest_get32(at + shared::TEXT_LEN)).min(shared::TEXT_MOST) as usize;
                let mut text = vec![0u8; len];
                guest::tm_guest_copy_out(text.as_mut_ptr(), at + shared::TEXT, len);
                (pc, String::from_utf8_lossy(&text).into_owned())
            },
            || {
                let at = shared_of(self.k);
                (
                    guest::tm_guest_get32(at + shared::EXCEPTION_VECTOR) as u32,
                    guest::tm_guest_get64(at + shared::EXCEPTION_CODE),
                    guest::tm_guest_get64(at + shared::EXCEPTION_ADDR),
                )
            },
        )
    }

    fn state(&mut self) -> State {
        let len = unsafe { tm_vcpu_state() } as usize;
        let mut bytes = vec![0u8; len];
        guest::tm_guest_copy_out(bytes.as_mut_ptr(), shared_of(self.k) + shared::STATE, len);
        shared::state_from(&bytes).expect("the engine's state is a state")
    }

    fn set_state(&mut self, state: &State) {
        let len = put_state(self.k, state);
        assert_ne!(
            unsafe { tm_vcpu_set_state(len) },
            0,
            "the engine took the state"
        );
    }

    fn kicker(&self) -> Arc<dyn Kick> {
        Arc::new(Kicker(self.k))
    }
}

/// `state` as bytes at processor `k`'s shared place: their number.
fn put_state(k: u32, state: &State) -> u32 {
    let bytes = shared::state_bytes(state);
    assert!(
        bytes.len() as u64 <= shared::STATE_MOST,
        "a state fits its place"
    );
    guest::tm_guest_copy_in(shared_of(k) + shared::STATE, bytes.as_ptr(), bytes.len());
    bytes.len() as u32
}

/// A processor's attention, through the engine's module on the calling thread.
struct Kicker(u32);

impl Kick for Kicker {
    fn kick(&self, reason: KickReason) {
        let reason = match reason {
            KickReason::Interrupt => 0,
            KickReason::Stop => 1,
        };
        unsafe { tm_vcpu_kick(self.0, reason) }
    }
}

/// The engine has things for this thread that the page hands over only between two calls into the modules.
pub fn inbox() -> bool {
    unsafe { tm_vcpu_inbox() != 0 }
}

/// The machine as the running processor sees it.
fn port() -> &'static mut <Isa as tm_engine_api::Isa>::Machine<'static> {
    // SAFETY: set while the vCPU runs (the engine asks only then), and used by one question at a time
    unsafe {
        &mut *PORT
            .get()
            .expect("a question of the engine while no vCPU runs")
    }
}

/// Where the running processor's question passes and answers what is not its numbers.
fn call_at() -> u64 {
    shared_of(RUNNING.get()) + shared::CALL
}

#[cfg(feature = "x86_64-q35")]
mod calls {
    use super::{call_at, guest, port};

    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_read(addr: u64, size: u32) -> u64 {
        port().mmio_read(addr, size)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_write(addr: u64, size: u32, value: u64) {
        port().mmio_write(addr, size, value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_io_in(port_no: u32, size: u32) -> u32 {
        port().io_in(port_no as u16, size)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_io_out(port_no: u32, size: u32, value: u32) {
        port().io_out(port_no as u16, size, value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_tsc() -> u64 {
        port().tsc()
    }
    /// 1 and the value in the shared place, or 0 (not the machine's MSR)
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_msr_read(msr: u32) -> u32 {
        match port().msr_read(msr) {
            Some(v) => {
                guest::tm_guest_put64(call_at(), v);
                1
            }
            None => 0,
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_msr_write(msr: u32, value: u64) -> u32 {
        port().msr_write(msr, value).is_some() as u32
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_cr8_read() -> u64 {
        port().cr8_read()
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_cr8_write(value: u64) {
        port().cr8_write(value)
    }
    /// the four words in the shared place
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_cpuid(leaf: u32, subleaf: u32) {
        let r = port().cpuid(leaf, subleaf);
        for (i, w) in r.iter().enumerate() {
            guest::tm_guest_put32(call_at() + 4 * i as u64, *w as u64);
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_random() -> u64 {
        port().random()
    }
    /// the vector, or -1 (none)
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_pending_interrupt() -> i32 {
        port().pending_interrupt().map_or(-1, |v| v as i32)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_acknowledge_interrupt(vector: u32) {
        port().acknowledge_interrupt(vector as u8)
    }
}

#[cfg(feature = "aarch64-virt")]
mod calls {
    use super::{call_at, guest, port};
    use tm_cpu_aarch64::platform::{Call, CallOutcome, SysReg};

    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_read(addr: u64, size: u32) -> u64 {
        port().mmio_read(addr, size)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_write(addr: u64, size: u32, value: u64) {
        port().mmio_write(addr, size, value)
    }
    /// 1 and the value in the shared place, or 0 (not the machine's register)
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_sysreg_read(reg: u32) -> u32 {
        match port().sysreg_read(SysReg(reg as u16)) {
            Some(v) => {
                guest::tm_guest_put64(call_at(), v);
                1
            }
            None => 0,
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_sysreg_write(reg: u32, value: u64) -> u32 {
        port().sysreg_write(SysReg(reg as u16), value).is_some() as u32
    }
    /// X0..X3 in the shared place, both ways; 0 done, 1 undefined, 2 the processor turns itself off
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_call(kind: u32, imm: u32) -> u32 {
        let at = call_at();
        let mut x = [0u64; 31];
        for (i, r) in x[..4].iter_mut().enumerate() {
            *r = guest::tm_guest_get64(at + 8 * i as u64);
        }
        let kind = if kind == 0 { Call::Hvc } else { Call::Smc };
        let outcome = port().call(kind, imm as u16, &mut x);
        for (i, r) in x[..4].iter().enumerate() {
            guest::tm_guest_put64(at + 8 * i as u64, *r);
        }
        match outcome {
            CallOutcome::Done => 0,
            CallOutcome::Undefined => 1,
            CallOutcome::Off => 2,
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_irq_pending() -> u32 {
        port().irq_pending() as u32
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_fiq_pending() -> u32 {
        port().fiq_pending() as u32
    }
}

#[cfg(feature = "riscv64-virt")]
mod calls {
    use super::{call_at, guest, port};
    use tm_cpu_riscv64::platform::CallOutcome;

    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_read(addr: u64, size: u32) -> u64 {
        port().mmio_read(addr, size)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_mmio_write(addr: u64, size: u32, value: u64) {
        port().mmio_write(addr, size, value)
    }
    /// 1 and the value in the shared place, or 0: the machine has no such CSR
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_csr_read(csr: u32) -> u32 {
        match port().csr_read(csr as u16) {
            Some(v) => {
                guest::tm_guest_put64(call_at(), v);
                1
            }
            None => 0,
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_csr_write(csr: u32, value: u64) -> u32 {
        port().csr_write(csr as u16, value).is_some() as u32
    }
    /// a0..a7 in the shared place, both ways; 0 done, 1 the hart stops itself, 2 it waits for an interrupt, 3 done
    /// and the other harts must forget their translations
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_sbi() -> u32 {
        let at = call_at();
        let mut a = [0u64; 8];
        for (i, r) in a.iter_mut().enumerate() {
            *r = guest::tm_guest_get64(at + 8 * i as u64);
        }
        let outcome = port().sbi(&mut a);
        for (i, r) in a.iter().enumerate() {
            guest::tm_guest_put64(at + 8 * i as u64, *r);
        }
        match outcome {
            CallOutcome::Done => 0,
            CallOutcome::Off => 1,
            CallOutcome::Wait => 2,
            CallOutcome::RemoteFence => 3,
        }
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_interrupts() -> u64 {
        port().interrupts()
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn tm_m_enabled(sie: u64) {
        port().enabled(sie)
    }
}
