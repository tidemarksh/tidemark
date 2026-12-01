//! The S-mode parts the comparison with QEMU's user mode does not reach: traps and their return, interrupts, the
//! CSRs' privilege and fields, SBI calls, WFI, the effects on translation.
#![allow(clippy::field_reassign_with_default)]

use crate::arch::{Activity, ArchState, irq, level, sstatus};
use crate::exc::{INTERRUPT, cause};
use crate::mem::{FlatMem, Memory, NoPlatform};
use crate::platform::{CallOutcome, Platform, csr as mcsr};
use crate::step::{Step, SysEffect, step};

const BASE: u64 = 0x8000_0000;

/// A machine with lines software sets, a time and a comparator, and an SBI that answers BASE's GET_SPEC_VERSION.
#[derive(Default)]
struct TestPlatform {
    lines: u64,
    time: u64,
    stimecmp: u64,
    calls: Vec<[u64; 8]>,
}

impl Platform for TestPlatform {
    fn mmio_read(&mut self, _addr: u64, _size: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _addr: u64, _size: u32, _value: u64) {}
    fn csr_read(&mut self, csr: u16) -> Option<u64> {
        match csr {
            mcsr::TIME => Some(self.time),
            mcsr::STIMECMP => Some(self.stimecmp),
            _ => None,
        }
    }
    fn csr_write(&mut self, csr: u16, value: u64) -> Option<()> {
        (csr == mcsr::STIMECMP).then(|| self.stimecmp = value)
    }
    fn sbi(&mut self, a: &mut [u64; 8]) -> CallOutcome {
        self.calls.push(*a);
        if a[7] == 0x48534d && a[6] == 1 {
            // HSM HART_STOP
            return CallOutcome::Off;
        }
        a[0] = 0;
        a[1] = 0x0200_0000;
        CallOutcome::Done
    }
    fn interrupts(&mut self) -> u64 {
        let l = self.lines;
        // (an IPI is an event: taken once)
        self.lines &= !(1 << irq::SSI);
        l
    }
}

struct Mem {
    flat: FlatMem,
    platform: TestPlatform,
}

impl Memory for Mem {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), crate::exc::Fault> {
        self.flat.read(st, va, out)
    }
    fn write(&mut self, st: &ArchState, va: u64, data: &[u8]) -> Result<(), crate::exc::Fault> {
        self.flat.write(st, va, data)
    }
    fn fetch16(&mut self, st: &ArchState, va: u64) -> Result<u16, crate::exc::Fault> {
        self.flat.fetch16(st, va)
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}

/// Memory with `code` (32-bit words) at BASE.
fn mem(code: &[u32]) -> Mem {
    let mut bytes = vec![0u8; 0x10000];
    for (k, w) in code.iter().enumerate() {
        bytes[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    Mem {
        flat: FlatMem {
            base: BASE,
            bytes,
            platform: NoPlatform,
        },
        platform: TestPlatform::default(),
    }
}

fn run(st: &mut ArchState, m: &mut Mem, n: usize) -> Vec<SysEffect> {
    let mut fx = Vec::new();
    for _ in 0..n {
        assert_eq!(step(st, m, &mut fx), Step::Done, "at {:#x}", st.pc);
    }
    fx
}

/// csrrw rd, csr, rs1
fn csrrw(rd: u32, csr: u32, rs1: u32) -> u32 {
    (csr << 20) | (rs1 << 15) | (1 << 12) | (rd << 7) | 0x73
}

/// csrrs rd, csr, rs1
fn csrrs(rd: u32, csr: u32, rs1: u32) -> u32 {
    (csr << 20) | (rs1 << 15) | (2 << 12) | (rd << 7) | 0x73
}

#[test]
fn an_ecall_from_u_mode_traps_and_sret_returns_after_it() {
    // 0x0: ecall (U-mode); the handler at 0x100: csrr t0, sepc; addi t0, t0, 4; csrw sepc, t0; sret
    let mut code = vec![0x0000_0073u32];
    code.resize(0x40, 0x13);
    code.extend([
        csrrs(5, 0x141, 0),
        0x0042_8293,
        csrrw(0, 0x141, 5),
        0x1020_0073,
    ]);
    let mut m = mem(&code);
    let mut st = ArchState::default();
    st.level = level::U;
    st.pc = BASE;
    st.csr.stvec = BASE + 0x100;
    st.csr.sstatus = sstatus::SIE;
    run(&mut st, &mut m, 1);
    assert_eq!((st.level, st.pc), (level::S, BASE + 0x100));
    assert_eq!((st.csr.scause, st.csr.sepc), (cause::ECALL_U as u64, BASE));
    // SIE went into SPIE, SPP is U
    assert_eq!(
        st.csr.sstatus & (sstatus::SIE | sstatus::SPIE | sstatus::SPP),
        sstatus::SPIE
    );
    let fx = run(&mut st, &mut m, 4);
    assert_eq!((st.level, st.pc), (level::U, BASE + 4));
    assert_eq!(
        st.csr.sstatus & (sstatus::SIE | sstatus::SPIE),
        sstatus::SIE | sstatus::SPIE
    );
    assert!(fx.contains(&SysEffect::ModeChanged));
}

#[test]
fn s_mode_csrs_are_illegal_from_u_mode() {
    let mut m = mem(&[csrrs(5, 0x100, 0)]);
    let mut st = ArchState::default();
    st.level = level::U;
    st.pc = BASE;
    st.csr.stvec = BASE + 0x200;
    run(&mut st, &mut m, 1);
    assert_eq!(st.csr.scause, cause::ILLEGAL as u64);
    assert_eq!(st.csr.stval, csrrs(5, 0x100, 0) as u64);
}

#[test]
fn a_pending_interrupt_is_taken_when_enabled() {
    // nops
    let mut m = mem(&[0x13; 8]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.csr.stvec = (BASE + 0x400) | 1;
    st.csr.sie = 1 << irq::STI;
    m.platform.lines = 1 << irq::STI;
    // S-mode with SIE clear: not taken
    run(&mut st, &mut m, 1);
    assert_eq!(st.pc, BASE + 4);
    st.csr.sstatus |= sstatus::SIE;
    run(&mut st, &mut m, 1);
    // vectored: base + 4 * cause
    assert_eq!(st.pc, BASE + 0x400 + 4 * irq::STI as u64);
    assert_eq!(st.csr.scause, INTERRUPT | irq::STI as u64);
    assert_eq!(st.csr.sepc, BASE + 4);
}

#[test]
fn an_ipi_stays_pending_in_sip_until_cleared() {
    let mut m = mem(&[csrrs(5, 0x144, 0), csrrw(0, 0x144, 0)]);
    let mut st = ArchState::default();
    st.pc = BASE;
    m.platform.lines = 1 << irq::SSI;
    run(&mut st, &mut m, 2);
    assert_eq!(st.x[5], 1 << irq::SSI);
    assert_eq!(st.csr.sip, 0);
}

#[test]
fn wfi_waits_until_an_enabled_interrupt_is_pending() {
    let mut m = mem(&[0x1050_0073, 0x13]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.csr.sie = 1 << irq::SEI;
    let mut fx = Vec::new();
    assert_eq!(step(&mut st, &mut m, &mut fx), Step::Waiting);
    assert_eq!(step(&mut st, &mut m, &mut fx), Step::Waiting);
    // pending and enabled in sie wakes it, though SIE is clear: it goes on after the WFI
    m.platform.lines = 1 << irq::SEI;
    assert_eq!(step(&mut st, &mut m, &mut fx), Step::Done);
    assert_eq!((st.activity, st.pc), (Activity::Running, BASE + 8));
}

#[test]
fn an_ecall_from_s_mode_is_an_sbi_call() {
    let mut m = mem(&[0x0000_0073, 0x0000_0073]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.x[17] = 0x10;
    st.x[16] = 0;
    run(&mut st, &mut m, 1);
    assert_eq!((st.pc, st.x[10], st.x[11]), (BASE + 4, 0, 0x0200_0000));
    assert_eq!(m.platform.calls[0][7], 0x10);
    // HSM's HART_STOP turns the hart off
    st.x[17] = 0x48534d;
    st.x[16] = 1;
    let mut fx = Vec::new();
    assert_eq!(step(&mut st, &mut m, &mut fx), Step::Off);
    assert_eq!(st.activity, Activity::Off);
}

#[test]
fn time_and_stimecmp_are_the_machines() {
    let mut m = mem(&[csrrs(5, 0xc01, 0), csrrw(0, 0x14d, 6)]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.x[6] = 12345;
    m.platform.time = 777;
    let fx = run(&mut st, &mut m, 2);
    assert_eq!((st.x[5], m.platform.stimecmp), (777, 12345));
    assert!(fx.contains(&SysEffect::InterruptWindow));
}

#[test]
fn satp_and_sfence_tell_the_engine() {
    // csrw satp, t0 (Sv39); csrw satp, t1 (another table); sfence.vma a0, zero; sfence.vma zero, zero
    let mut m = mem(&[
        csrrw(0, 0x180, 5),
        csrrw(0, 0x180, 6),
        0x1205_0073,
        0x1200_0073,
    ]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.x[5] = 8 << 60 | 0x80000;
    st.x[6] = 8 << 60 | 0x80001;
    st.x[10] = 0x1234_5000;
    let fx = run(&mut st, &mut m, 4);
    assert_eq!(
        fx,
        vec![
            SysEffect::TranslationChanged,
            SysEffect::AddressSpaceChanged,
            SysEffect::TlbFlushPage(0x1234_5000),
            SysEffect::TlbFlushAll
        ]
    );
    // a mode there is not (Sv32's) leaves satp as it was
    let mut m = mem(&[csrrw(0, 0x180, 5)]);
    st.pc = BASE;
    st.x[5] = 1 << 60;
    run(&mut st, &mut m, 1);
    assert_eq!(st.csr.satp, 8 << 60 | 0x80001);
}

#[test]
fn floating_point_is_illegal_while_the_unit_is_off() {
    // fadd.d f0, f1, f2
    let mut m = mem(&[0x0220_f053]);
    let mut st = ArchState::default();
    st.pc = BASE;
    st.csr.stvec = BASE + 0x100;
    run(&mut st, &mut m, 1);
    assert_eq!(st.csr.scause, cause::ILLEGAL as u64);
    // on: done, and the unit is dirty
    st.pc = BASE;
    st.csr.sstatus = 1 << 13;
    run(&mut st, &mut m, 1);
    assert_eq!(st.fs(), 3);
}
