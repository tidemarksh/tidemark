//! What a processor needs from the machine around it.

/// What an SBI call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    /// answered in a0 and a1: the processor goes on after the ECALL
    Done,
    /// the hart stops itself (HSM's HART_STOP)
    Off,
    /// the hart waits for an interrupt, as after WFI (HSM's retentive HART_SUSPEND), and goes on after the ECALL
    Wait,
    /// done; the translations other harts remember must go before they go on (RFENCE's SFENCE.VMA on other harts)
    RemoteFence,
}

/// The CSRs the machine provides (their numbers).
pub mod csr {
    /// the time (Zicntr's `time`, the machine's timer)
    pub const TIME: u16 = 0xc01;
    /// the S-mode timer's comparator (Sstc)
    pub const STIMECMP: u16 = 0x14d;
}

pub trait Platform {
    /// Device memory: an access of `size` bytes (1, 2, 4, 8) at a physical address that is not RAM.
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64;
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64);

    /// A CSR the machine provides ([`csr`]): `None` when the machine has no such register (the instruction is then
    /// illegal).
    fn csr_read(&mut self, csr: u16) -> Option<u64>;
    fn csr_write(&mut self, csr: u16, value: u64) -> Option<()>;

    /// ECALL from S-mode: a call to the supervisor's execution environment (SBI), with a0..a7 in `a`; the answer goes
    /// into a0 and a1.
    fn sbi(&mut self, a: &mut [u64; 8]) -> CallOutcome;

    /// The machine's interrupt lines for this hart, as bits of `sip`: the external (SEIP) and timer (STIP) lines as
    /// levels, and SSIP if a software interrupt (an IPI) was sent to it since this was last asked (the hart keeps
    /// it pending in its own `sip` until software clears it).
    fn interrupts(&mut self) -> u64;

    /// The interrupts the processor takes are now these (`sie`): a halted processor is woken when one of their lines
    /// is up, and only then (WFI ends for an interrupt pending and enabled in `sie`).
    fn enabled(&mut self, _sie: u64) {}

    /// The operating system is outside the processor: the processor runs U-mode only; an exception it would take to
    /// S-mode is not taken but ends the run ([`crate::step::Step::User`]). The answer does not change while the
    /// processor exists.
    fn user_only(&self) -> bool {
        false
    }
}
