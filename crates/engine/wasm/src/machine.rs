//! The machine's answers to a processor's questions: the product's functions, which the page puts into this
//! module's function table from slot [`tm_machine_base`] on, in the order of [`CALLS`] (the product's module exports
//! them under those names). Calling one is calling its slot. What a question passes or answers besides its numbers
//! is in the processor's bytes of the shared place (`tm_engine_api::shared::CALL`).

use std::cell::Cell;

use tm_engine_api::shared;
use tm_memory::guest;

thread_local! {
    /// The table slot of the first function (`tm_machine_base`).
    static BASE: Cell<u32> = const { Cell::new(0) };
}

/// The product's functions are in this thread's table from slot `base` on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_machine_base(base: u32) {
    BASE.set(base);
}

/// The names of the product's functions, in their order in the table, each ended by a zero byte (where they are in
/// this module's memory; `tm_machine_calls_len`: how many bytes).
#[unsafe(no_mangle)]
pub extern "C" fn tm_machine_calls() -> *const u8 {
    NAMES.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_machine_calls_len() -> usize {
    NAMES.len()
}

/// The function in slot `k` of the product's (a function pointer is a table index).
macro_rules! slot {
    ($k:expr, fn($($p:ty),*) $(-> $r:ty)?) => {{
        let f: extern "C" fn($($p),*) $(-> $r)? = unsafe { std::mem::transmute((BASE.get() + $k) as usize) };
        f
    }};
}

/// Processor `k`'s questions.
pub struct Calls {
    /// where its bytes of the shared place are
    at: u64,
}

impl Calls {
    pub fn new(k: u32) -> Calls {
        Calls {
            at: crate::shared_of(k) + shared::CALL,
        }
    }
}

#[cfg(feature = "x86_64")]
const NAMES: &[u8] =
    b"tm_m_mmio_read\0tm_m_mmio_write\0tm_m_io_in\0tm_m_io_out\0tm_m_tsc\0tm_m_msr_read\0\
tm_m_msr_write\0tm_m_cr8_read\0tm_m_cr8_write\0tm_m_cpuid\0tm_m_random\0tm_m_pending_interrupt\0\
tm_m_acknowledge_interrupt\0";

/// x86: an MSR's value (a read the machine answered) and CPUID's four words are in the shared place.
#[cfg(feature = "x86_64")]
impl tm_cpu_x86_64::Platform for Calls {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        slot!(0, fn(u64, u32) -> u64)(addr, size)
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        slot!(1, fn(u64, u32, u64))(addr, size, value)
    }
    fn io_in(&mut self, port: u16, size: u32) -> u32 {
        slot!(2, fn(u32, u32) -> u32)(port as u32, size)
    }
    fn io_out(&mut self, port: u16, size: u32, value: u32) {
        slot!(3, fn(u32, u32, u32))(port as u32, size, value)
    }
    fn tsc(&mut self) -> u64 {
        slot!(4, fn() -> u64)()
    }
    fn msr_read(&mut self, msr: u32) -> Option<u64> {
        (slot!(5, fn(u32) -> u32)(msr) != 0).then(|| guest::tm_guest_get64(self.at))
    }
    fn msr_write(&mut self, msr: u32, value: u64) -> Option<()> {
        (slot!(6, fn(u32, u64) -> u32)(msr, value) != 0).then_some(())
    }
    fn cr8_read(&mut self) -> u64 {
        slot!(7, fn() -> u64)()
    }
    fn cr8_write(&mut self, value: u64) {
        slot!(8, fn(u64))(value)
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        slot!(9, fn(u32, u32))(leaf, subleaf);
        std::array::from_fn(|i| guest::tm_guest_get32(self.at + 4 * i as u64) as u32)
    }
    fn random(&mut self) -> u64 {
        slot!(10, fn() -> u64)()
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        u8::try_from(slot!(11, fn() -> i32)()).ok()
    }
    fn acknowledge_interrupt(&mut self, vector: u8) {
        slot!(12, fn(u32))(vector as u32)
    }
    fn user_only(&self) -> bool {
        crate::user_only()
    }
}

#[cfg(feature = "aarch64")]
const NAMES: &[u8] =
    b"tm_m_mmio_read\0tm_m_mmio_write\0tm_m_sysreg_read\0tm_m_sysreg_write\0tm_m_call\0tm_m_irq_pending\0\
tm_m_fiq_pending\0";

/// AArch64: a system register's value (a read the machine answered) and a firmware call's X0..X3 are in the shared
/// place.
#[cfg(feature = "aarch64")]
impl tm_cpu_aarch64::Platform for Calls {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        slot!(0, fn(u64, u32) -> u64)(addr, size)
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        slot!(1, fn(u64, u32, u64))(addr, size, value)
    }
    fn sysreg_read(&mut self, reg: tm_cpu_aarch64::platform::SysReg) -> Option<u64> {
        (slot!(2, fn(u32) -> u32)(reg.0 as u32) != 0).then(|| guest::tm_guest_get64(self.at))
    }
    fn sysreg_write(&mut self, reg: tm_cpu_aarch64::platform::SysReg, value: u64) -> Option<()> {
        (slot!(3, fn(u32, u64) -> u32)(reg.0 as u32, value) != 0).then_some(())
    }
    fn call(
        &mut self,
        kind: tm_cpu_aarch64::platform::Call,
        imm: u16,
        x: &mut [u64; 31],
    ) -> tm_cpu_aarch64::platform::CallOutcome {
        use tm_cpu_aarch64::platform::{Call, CallOutcome};
        for (i, r) in x[..4].iter().enumerate() {
            guest::tm_guest_put64(self.at + 8 * i as u64, *r);
        }
        let kind = match kind {
            Call::Hvc => 0,
            Call::Smc => 1,
        };
        let outcome = slot!(4, fn(u32, u32) -> u32)(kind, imm as u32);
        for (i, r) in x[..4].iter_mut().enumerate() {
            *r = guest::tm_guest_get64(self.at + 8 * i as u64);
        }
        match outcome {
            0 => CallOutcome::Done,
            1 => CallOutcome::Undefined,
            _ => CallOutcome::Off,
        }
    }
    fn irq_pending(&mut self) -> bool {
        slot!(5, fn() -> u32)() != 0
    }
    fn fiq_pending(&mut self) -> bool {
        slot!(6, fn() -> u32)() != 0
    }
    fn user_only(&self) -> bool {
        crate::user_only()
    }
}

#[cfg(feature = "riscv64")]
const NAMES: &[u8] =
    b"tm_m_mmio_read\0tm_m_mmio_write\0tm_m_csr_read\0tm_m_csr_write\0tm_m_sbi\0tm_m_interrupts\0\
tm_m_enabled\0";

/// RISC-V: a CSR's value (a read the machine answered) and an SBI call's a0..a7 are in the shared place.
#[cfg(feature = "riscv64")]
impl tm_cpu_riscv64::Platform for Calls {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        slot!(0, fn(u64, u32) -> u64)(addr, size)
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        slot!(1, fn(u64, u32, u64))(addr, size, value)
    }
    fn csr_read(&mut self, csr: u16) -> Option<u64> {
        (slot!(2, fn(u32) -> u32)(csr as u32) != 0).then(|| guest::tm_guest_get64(self.at))
    }
    fn csr_write(&mut self, csr: u16, value: u64) -> Option<()> {
        (slot!(3, fn(u32, u64) -> u32)(csr as u32, value) != 0).then_some(())
    }
    fn sbi(&mut self, a: &mut [u64; 8]) -> tm_cpu_riscv64::platform::CallOutcome {
        use tm_cpu_riscv64::platform::CallOutcome;
        for (i, r) in a.iter().enumerate() {
            guest::tm_guest_put64(self.at + 8 * i as u64, *r);
        }
        let outcome = slot!(4, fn() -> u32)();
        for (i, r) in a.iter_mut().enumerate() {
            *r = guest::tm_guest_get64(self.at + 8 * i as u64);
        }
        match outcome {
            0 => CallOutcome::Done,
            1 => CallOutcome::Off,
            2 => CallOutcome::Wait,
            _ => CallOutcome::RemoteFence,
        }
    }
    fn interrupts(&mut self) -> u64 {
        slot!(5, fn() -> u64)()
    }
    fn enabled(&mut self, sie: u64) {
        slot!(6, fn(u64))(sie)
    }
    fn user_only(&self) -> bool {
        crate::user_only()
    }
}
