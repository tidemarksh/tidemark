//! Unit tests of the AArch64 virt machine's devices.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tm_cpu_aarch64::platform::{CallOutcome, SysReg};
use tm_memory::PhysMem;

use crate::{CNTFRQ, Virt, irq, map};

fn machine(cpus: usize) -> (Virt, Arc<AtomicU64>) {
    let ns = Arc::new(AtomicU64::new(1_000));
    let n = ns.clone();
    let ram = 64 << 20;
    let mem = PhysMem::alloc(ram, Virt::ram_regions(ram), None);
    (
        Virt::new(
            mem,
            ram,
            cpus,
            Arc::new(move || n.load(Ordering::SeqCst)),
            0,
        ),
        ns,
    )
}

const IAR1: SysReg = SysReg::new(3, 0, 12, 12, 0);
const EOIR1: SysReg = SysReg::new(3, 0, 12, 12, 1);
const PMR: SysReg = SysReg::new(3, 0, 4, 6, 0);
const IGRPEN1: SysReg = SysReg::new(3, 0, 12, 12, 7);
const CNTV_CTL: SysReg = SysReg::new(3, 3, 14, 3, 1);
const CNTV_TVAL: SysReg = SysReg::new(3, 3, 14, 3, 0);

/// The distributor and the CPU interface set up as Linux does: group 1 everywhere, enabled.
fn enable(v: &mut Virt, spi: u32, prio: u8) {
    v.mmio_write(0, map::GICD, 4, 0b10);
    v.mmio_write(0, map::GICD + 0x80 + 4, 4, u32::MAX as u64);
    v.mmio_write(0, map::GICD + 0x100 + 4, 4, 1 << spi);
    v.mmio_write(0, map::GICD + 0x400 + 32 + spi as u64, 1, prio as u64);
    // the SGI frame of the redistributor: group 1 and enabled for the PPIs
    v.mmio_write(0, map::GICR + 0x10000 + 0x80, 4, u32::MAX as u64);
    v.mmio_write(0, map::GICR + 0x10000 + 0x100, 4, 1 << irq::TIMER_VIRT);
    v.mmio_write(
        0,
        map::GICR + 0x10000 + 0x400 + irq::TIMER_VIRT as u64,
        1,
        0xa0,
    );
    v.sysreg_write(0, PMR, 0xf0).unwrap();
    v.sysreg_write(0, IGRPEN1, 1).unwrap();
}

#[test]
fn the_uart_interrupt_through_the_gic() {
    let (mut v, _) = machine(1);
    enable(&mut v, irq::UART, 0x80);
    assert!(!v.irq_pending(0));
    // the PL011's receive interrupt, unmasked by the driver
    v.mmio_write(0, map::UART + 0x38, 4, 1 << 4);
    v.uart.input(b"x");
    v.changed();
    assert!(v.irq_pending(0));
    assert_eq!(v.sysreg_read(0, IAR1), Some(32 + irq::UART as u64));
    // active: no longer signalled
    assert!(!v.irq_pending(0));
    assert_eq!(v.mmio_read(0, map::UART, 4), b'x' as u64);
    v.sysreg_write(0, EOIR1, 32 + irq::UART as u64).unwrap();
    assert!(!v.irq_pending(0), "the line went down with the read");
    assert_eq!(v.sysreg_read(0, IAR1), Some(crate::gic::SPURIOUS as u64));
}

#[test]
fn the_virtual_timer_fires_at_its_deadline() {
    let (mut v, ns) = machine(1);
    enable(&mut v, irq::UART, 0x80);
    // 1 ms from now
    let ticks = CNTFRQ / 1000;
    v.sysreg_write(0, CNTV_TVAL, ticks).unwrap();
    v.sysreg_write(0, CNTV_CTL, 1).unwrap();
    assert!(!v.irq_pending(0));
    let at = v.next_timer_ns(0).unwrap();
    assert!(at > 1_000 && at <= 1_000 + 1_000_000);
    ns.store(at + 1, Ordering::SeqCst);
    assert!(
        v.irq_pending(0),
        "the cached line is computed again at the deadline"
    );
    assert_eq!(v.sysreg_read(0, IAR1), Some(irq::TIMER_VIRT as u64));
    // ISTATUS
    assert_eq!(v.sysreg_read(0, CNTV_CTL).unwrap() & 4, 4);
}

#[test]
fn priorities_and_the_running_priority() {
    let (mut v, _) = machine(1);
    // two shared interrupts no device drives: 10 at priority 0xc0, 11 at 0x40
    enable(&mut v, 10, 0xc0);
    v.mmio_write(0, map::GICD + 0x100 + 4, 4, (1 << 10) | (1 << 11));
    v.mmio_write(0, map::GICD + 0x400 + 32 + 11, 1, 0x40);
    v.gic.set_spi(10, true);
    v.changed();
    assert_eq!(v.sysreg_read(0, IAR1), Some(32 + 10));
    // a higher priority one preempts the running one
    v.gic.set_spi(11, true);
    v.changed();
    assert!(v.irq_pending(0));
    assert_eq!(v.sysreg_read(0, IAR1), Some(32 + 11));
    // while 11 runs, nothing else is signalled; after its end, 10 is still active (not signalled again)
    assert!(!v.irq_pending(0));
    v.sysreg_write(0, EOIR1, 32 + 11).unwrap();
    v.sysreg_write(0, EOIR1, 32 + 10).unwrap();
    // both lines still high (level): pending again, the higher priority first
    assert_eq!(v.sysreg_read(0, IAR1), Some(32 + 11));
}

#[test]
fn psci() {
    let (mut v, _) = machine(2);
    let mut x = [0u64; 31];
    x[0] = 0x8400_0000;
    assert_eq!(v.psci(0, &mut x), CallOutcome::Done);
    assert_eq!(x[0], 0x0001_0000);
    // CPU_ON of processor 1 at 0x4008_0000, then it is "on pending"; again: already on
    x[0] = 0xc400_0003;
    x[1] = 1;
    x[2] = 0x4008_0000;
    x[3] = 7;
    v.psci(0, &mut x);
    assert_eq!(x[0], 0);
    assert_eq!(
        v.cpus[1],
        crate::CpuPower::Starting {
            entry: 0x4008_0000,
            context: 7
        }
    );
    x[0] = 0xc400_0003;
    x[1] = 1;
    v.psci(0, &mut x);
    assert_eq!(x[0] as i64, -4);
    x[0] = 0x8400_0008;
    v.psci(0, &mut x);
    assert_eq!(v.power, Some(crate::PowerRequest::Off));
}

/// The power button as Linux's gpio-keys sets it up: line 3 an input, both edges, enabled; a press is an interrupt
/// with the line high, released 100 ms later (another edge).
#[test]
fn the_power_button() {
    let (mut v, ns) = machine(1);
    let gpio = map::GPIO;
    v.mmio_write(0, gpio + 0x404, 1, 0);
    v.mmio_write(0, gpio + 0x408, 1, 1 << 3);
    v.mmio_write(0, gpio + 0x410, 1, 1 << 3);
    assert!(!v.gpio.irq());
    v.power_button();
    assert!(v.gpio.irq());
    // the data register, its address masking line 3
    assert_eq!(v.mmio_read(0, gpio + (1 << (3 + 2)), 1), 1 << 3);
    v.mmio_write(0, gpio + 0x41c, 1, 1 << 3);
    assert!(!v.gpio.irq());
    ns.store(1_000 + tm_devices::pl061::PRESS_NS + 1, Ordering::SeqCst);
    v.poll();
    assert!(v.gpio.irq(), "the release's edge");
    assert_eq!(v.mmio_read(0, gpio + (1 << (3 + 2)), 1), 0);
}

/// The device tree's structure: the header's fields agree, every node ends, the strings are where it says.
#[test]
fn the_device_tree_is_well_formed() {
    let (v, _) = machine(2);
    let dtb = v.device_tree("console=ttyAMA0", Some((0x4800_0000, 0x4900_0000)));
    let w = |at: usize| u32::from_be_bytes(dtb[at..at + 4].try_into().unwrap());
    assert_eq!(w(0), 0xd00d_feed);
    assert_eq!(w(4) as usize, dtb.len());
    let (st, sz) = (w(8) as usize, w(36) as usize);
    let strings = w(12) as usize;
    let mut at = st;
    let mut depth = 0i32;
    let mut names = Vec::new();
    loop {
        let t = w(at);
        at += 4;
        match t {
            1 => {
                let end = at + dtb[at..].iter().position(|b| *b == 0).unwrap();
                names.push(String::from_utf8(dtb[at..end].to_vec()).unwrap());
                at = (end + 1).next_multiple_of(4);
                depth += 1;
            }
            2 => depth -= 1,
            3 => {
                let len = w(at) as usize;
                let name = w(at + 4) as usize;
                assert!(strings + name < dtb.len());
                at = (at + 8 + len).next_multiple_of(4);
            }
            9 => break,
            _ => panic!("token {t} at {at}"),
        }
    }
    assert_eq!(depth, 0);
    assert_eq!(at, st + sz);
    for n in [
        "",
        "chosen",
        "memory@40000000",
        "cpu@1",
        "psci",
        "timer",
        "intc@8000000",
        "pl011@9000000",
    ] {
        assert!(names.iter().any(|m| m == n), "{n} in {names:?}");
    }
}
