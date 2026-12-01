//! The machine's parts without a processor: SBI, the timer, the PLIC through its registers, the device tree, the boot,
//! the saved state.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tm_cpu_riscv64::arch::irq as ip;
use tm_cpu_riscv64::platform::CallOutcome;
use tm_devices::Signal;
use tm_devices::virtio::{VirtioBlk, VirtioInput};
use tm_machine::Machine as _;
use tm_machine::pci::Function;
use tm_memory::PhysMem;

use crate::*;

/// A machine with two harts, a disk and a keyboard; its clock at `clock`.
fn machine(clock: Arc<AtomicU64>) -> Virt {
    let ram = 64 << 20;
    let mem = PhysMem::alloc(ram, Virt::ram_regions(ram), None);
    let mut v = Virt::new(
        mem,
        ram,
        2,
        Model::Rva20,
        Arc::new(move || clock.load(Ordering::SeqCst)),
        0,
    );
    let bar = v.pci.next_bar(&WINDOWS);
    v.pci.add(Function::Blk(VirtioBlk::new(
        1 << 30,
        Arc::new(Signal::default()),
        bar,
        false,
    )));
    let bar = v.pci.next_bar(&WINDOWS);
    v.pci.add(Function::Input(VirtioInput::keyboard(bar)));
    v
}

fn call(v: &mut Virt, k: usize, eid: u64, fid: u64, args: &[u64]) -> ([u64; 8], CallOutcome) {
    let mut a = [0u64; 8];
    a[..args.len()].copy_from_slice(args);
    a[6] = fid;
    a[7] = eid;
    let o = v.sbi(k, &mut a);
    (a, o)
}

#[test]
fn hsm_starts_a_stopped_hart_where_it_is_asked() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    // HART_GET_STATUS of hart 1: stopped
    assert_eq!(call(&mut v, 0, 0x48534d, 2, &[1]).0[..2], [0, 1]);
    // HART_START hart 1 at 0x8020_0000 with opaque 0x1234
    let (a, _) = call(&mut v, 0, 0x48534d, 0, &[1, 0x8020_0000, 0x1234]);
    assert_eq!(a[0], 0);
    assert_eq!(v.take_woken(), 0b10);
    let st = v.take_start(1, None).unwrap();
    assert_eq!((st.pc, st.x[10], st.x[11]), (0x8020_0000, 1, 0x1234));
    // started: a second start is refused
    assert_eq!(call(&mut v, 0, 0x48534d, 0, &[1, 0, 0]).0[0], -6i64 as u64);
    // HART_STOP turns the caller off
    assert_eq!(call(&mut v, 1, 0x48534d, 1, &[]).1, CallOutcome::Off);
}

#[test]
fn an_ipi_raises_ssip_once_and_set_timer_raises_stip_in_time() {
    let clock = Arc::new(AtomicU64::new(0));
    let mut v = machine(clock.clone());
    // send_ipi to hart 1 (mask 1 from base 1)
    assert_eq!(call(&mut v, 0, 0x735049, 0, &[1, 1]).0[0], 0);
    assert_eq!(v.take_lines(1) & (1 << ip::SSI), 1 << ip::SSI);
    assert_eq!(v.take_lines(1) & (1 << ip::SSI), 0);
    // a mask naming a hart there is not
    assert_eq!(call(&mut v, 0, 0x735049, 0, &[0b100, 0]).0[0], -3i64 as u64);
    // set_timer 1000 ticks (100 µs at 10 MHz) on hart 0
    call(&mut v, 0, 0x54494d45, 0, &[1000]);
    assert_eq!(v.lines(0) & (1 << ip::STI), 0);
    assert_eq!(v.next_timer_ns(0), Some(100_000));
    clock.store(100_000, Ordering::SeqCst);
    assert_eq!(v.lines(0) & (1 << ip::STI), 1 << ip::STI);
}

#[test]
fn srst_and_the_test_device_power_off_and_reset() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    call(&mut v, 0, 0x53525354, 0, &[1, 0]);
    assert_eq!(v.power, Some(PowerRequest::Reset));
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    v.mmio_write(0, map::TEST, 4, 0x5555);
    assert_eq!(v.power, Some(PowerRequest::Off));
}

#[test]
fn the_serial_ports_line_reaches_a_hart_through_the_plic() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    // source 10's priority 1, enabled for hart 0's S-mode context (1)
    v.mmio_write(0, map::PLIC + 4 * irq::UART as u64, 4, 1);
    v.mmio_write(0, map::PLIC + 0x2000 + 0x80, 4, 1 << irq::UART);
    // the 16550's receive interrupt, with OUT2
    v.mmio_write(0, map::UART + 1, 1, 1);
    v.mmio_write(0, map::UART + 4, 1, 0x08);
    v.console_input(b"x");
    assert_eq!(v.lines(0) & (1 << ip::SEI), 1 << ip::SEI);
    assert_eq!(
        v.mmio_read(0, map::PLIC + 0x20_0000 + 0x1000 + 4, 4),
        irq::UART as u64
    );
    // claimed: down until completed (the byte still waits)
    assert_eq!(v.lines(0) & (1 << ip::SEI), 0);
    v.mmio_write(0, map::PLIC + 0x20_0000 + 0x1000 + 4, 4, irq::UART as u64);
    assert_eq!(v.lines(0) & (1 << ip::SEI), 1 << ip::SEI);
    assert_eq!(v.mmio_read(0, map::UART, 1), b'x' as u64);
    assert_eq!(v.lines(0) & (1 << ip::SEI), 0);
}

#[test]
fn the_device_tree_names_the_machine() {
    let v = machine(Arc::new(AtomicU64::new(0)));
    let dt = v.device_tree(
        "console=ttyS0",
        Some((0x8400_0000, 0x8500_0000)),
        &[1, 2, 3, 4],
    );
    assert_eq!(&dt[..4], &[0xd0, 0x0d, 0xfe, 0xed]);
    let has = |s: &str| dt.windows(s.len()).any(|w| w == s.as_bytes());
    for s in [
        "riscv-virtio",
        "sifive,plic-1.0.0",
        "riscv,cpu-intc",
        "rv64imafdc_zicntr",
        "ns16550a",
        "google,goldfish-rtc",
        "pci-host-ecam-generic",
        "qemu,fw-cfg-mmio",
        "syscon-poweroff",
        "console=ttyS0",
    ] {
        assert!(has(s), "{s}");
    }
}

#[test]
fn a_kernel_starts_at_the_start_of_ram_with_the_device_tree_in_a1() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    let mut image = vec![0u8; 4096];
    image[48..56].copy_from_slice(b"RISCV\0\0\0");
    image[56..60].copy_from_slice(b"RSC\x05");
    let st = v
        .boot_linux(&image, Some(&[7; 100]), "console=ttyS0", &[])
        .unwrap();
    assert_eq!((st.pc, st.x[10]), (map::RAM, 0));
    let mut magic = [0u8; 4];
    v.mem.read(st.x[11], &mut magic).unwrap();
    assert_eq!(magic, [0xd0, 0x0d, 0xfe, 0xed]);
    assert!(v.boot_linux(&[0; 4096], None, "", &[]).is_err());
}

#[test]
fn a_state_reads_back_onto_a_new_machine() {
    let mut a = machine(Arc::new(AtomicU64::new(5_000_000_000)));
    a.uart.push_input(b"x");
    a.harts[1].stimecmp = 1234;
    a.harts[1].power = HartPower::Off;
    let mut cpu = tm_cpu_riscv64::ArchState {
        pc: 0xffff_ffff_8000_1234,
        ..Default::default()
    };
    cpu.x[3] = 42;
    let saved = a.save_state(&[Some(cpu), None]);
    let mut b = machine(Arc::new(AtomicU64::new(90_000_000_000)));
    let back = b.restore_state(state::decode(&saved).unwrap()).unwrap();
    assert_eq!(back[0].as_ref().unwrap().pc, 0xffff_ffff_8000_1234);
    assert_eq!(b.save_state(&back), saved);
    assert_eq!(b.now() - b.boot_ns, a.now() - a.boot_ns);
    let mut fewer = machine(Arc::new(AtomicU64::new(1)));
    fewer.pci.bus.devices.pop();
    assert!(fewer.restore_state(state::decode(&saved).unwrap()).is_err());
}

#[test]
fn pmu_offers_the_three_counters() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    // probe_extension(PMU)
    assert_eq!(call(&mut v, 0, 0x10, 3, &[0x504d55]).0[1], 1);
    assert_eq!(call(&mut v, 0, 0x504d55, 0, &[]).0[..2], [0, 3]);
    assert_eq!(call(&mut v, 0, 0x504d55, 1, &[2]).0[1], 0xc02 | 63 << 12);
    // config_matching(base 0, mask 0b101, flags 0, CPU_CYCLES): counter 0
    assert_eq!(
        call(&mut v, 0, 0x504d55, 2, &[0, 0b101, 0, 1, 0]).0[..2],
        [0, 0]
    );
}

#[test]
fn the_rva23_model_names_its_extensions() {
    let mut v = machine(Arc::new(AtomicU64::new(0)));
    v.model = Model::Rva23;
    let dt = v.device_tree("", None, &[]);
    let has = |s: &str| dt.windows(s.len()).any(|w| w == s.as_bytes());
    for s in [
        "zvbb",
        "zicond",
        "sstc",
        "riscv,cbom-block-size",
        "rv64imafdcbv_",
    ] {
        assert!(has(s), "{s}");
    }
    assert!(has("supm") && has("ssnpm") && !has("sscofpmf"));
    assert!(v.model.sstc() && !Model::Rva20.sstc());
}
