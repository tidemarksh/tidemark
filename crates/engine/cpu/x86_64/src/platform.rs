//! What a processor needs from the machine around it.

/// The machine as one virtual CPU sees it: device memory and ports, the parts of the local APIC that are CPU
/// registers, time, randomness, CPUID. Every access is passed on once and in program order.
pub trait Platform {
    /// Device memory: a guest-physical address outside RAM. `size` is 1, 2, 4 or 8.
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64;
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64);
    /// Port I/O. `size` is 1, 2 or 4.
    fn io_in(&mut self, port: u16, size: u32) -> u32;
    fn io_out(&mut self, port: u16, size: u32, value: u32);

    /// The machine's time-stamp counter: the same for every vCPU and monotonic (the guest's own offset is CPU
    /// state).
    fn tsc(&mut self) -> u64;
    /// MSRs that belong to the machine (APIC base, TSC deadline, ...). `None`: not a machine MSR.
    fn msr_read(&mut self, msr: u32) -> Option<u64>;
    fn msr_write(&mut self, msr: u32, value: u64) -> Option<()>;
    /// CR8, the task priority held in the local APIC.
    fn cr8_read(&mut self) -> u64;
    fn cr8_write(&mut self, value: u64);
    /// CPUID as this machine presents it to this vCPU: (eax, ebx, ecx, edx).
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4];
    /// 64 random bits (RDRAND, RDSEED).
    fn random(&mut self) -> u64;

    /// The vector of the highest-priority external interrupt the local APIC would deliver to this vCPU now.
    fn pending_interrupt(&mut self) -> Option<u8>;
    /// The vCPU takes that interrupt.
    fn acknowledge_interrupt(&mut self, vector: u8);
    /// The operating system is outside the processor (the program product's kernel, in wasm): the processor runs
    /// user mode only, and its system calls and exceptions are not delivered but end the run
    /// ([`crate::step::Step::User`]). The answer does not change while the processor exists.
    fn user_only(&self) -> bool {
        false
    }
}
