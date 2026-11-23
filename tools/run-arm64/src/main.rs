//! Boot an arm64 Linux kernel natively on the arm64 virt machine with one processor, the serial port (PL011) on
//! the terminal:
//!
//! ```sh
//! cargo run --release -p tm-run-arm64 -- <Image> [initrd] [-- bootargs...]
//! ```
//!
//! Every second of the run, nothing; at the end, the instructions run and their rate on stderr. `TM_RAM_MIB` sets
//! the RAM (default 1024), `TM_SECONDS` stops the run after that many seconds.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use tm_devices::virtio::{VirtioBlk, execute};
use tm_devices::{Disk, Signal};
use tm_engine_api::{Engine, Exit, Vcpu, VcpuId};
use tm_engine_arm64::InterpEngine;
use tm_isa_arm64::Platform;
use tm_isa_arm64::platform::{Call, CallOutcome, SysReg};
use tm_platform_arm64_virt::Virt;
use tm_platform_arm64_virt::pci::{Function, NoMsi};

/// A disk image held in memory (written back at the end when `TM_DISK_WRITE` is set).
struct MemDisk(Vec<u8>);

impl Disk for MemDisk {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let o = offset as usize;
        buf.copy_from_slice(&self.0[o..o + buf.len()]);
        Ok(())
    }
    fn write(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let o = offset as usize;
        self.0[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&mut self, offset: u64, len: u64, _unmap: bool) -> std::io::Result<()> {
        let o = offset as usize;
        self.0[o..o + len as usize].fill(0);
        Ok(())
    }
    fn discard(&mut self, _offset: u64, _len: u64) -> std::io::Result<()> {
        Ok(())
    }
}

/// Processor `k`'s view of the machine.
struct Port<'a> {
    virt: &'a mut Virt,
    k: usize,
}

impl Platform for Port<'_> {
    fn mmio_read(&mut self, addr: u64, size: u32) -> u64 {
        self.virt.mmio_read(self.k, addr, size)
    }
    fn mmio_write(&mut self, addr: u64, size: u32, value: u64) {
        self.virt.mmio_write(self.k, addr, size, value)
    }
    fn sysreg_read(&mut self, reg: SysReg) -> Option<u64> {
        self.virt.sysreg_read(self.k, reg)
    }
    fn sysreg_write(&mut self, reg: SysReg, value: u64) -> Option<()> {
        self.virt.sysreg_write(self.k, reg, value)
    }
    fn call(&mut self, kind: Call, imm: u16, x: &mut [u64; 31]) -> CallOutcome {
        if kind == Call::Hvc && imm == 0 {
            self.virt.psci(self.k, x)
        } else {
            CallOutcome::Undefined
        }
    }
    fn irq_pending(&mut self) -> bool {
        self.virt.irq_pending(self.k)
    }
    fn fiq_pending(&mut self) -> bool {
        self.virt.fiq_pending(self.k)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let files = &args[..split];
    let bootargs = if split < args.len() {
        args[split + 1..].join(" ")
    } else {
        "console=ttyAMA0 earlycon=pl011,0x9000000".to_string()
    };
    let Some(kernel_path) = files.first() else {
        eprintln!("usage: tm-run-arm64 <Image> [initrd] [-- bootargs...]");
        std::process::exit(2);
    };
    let kernel = std::fs::read(kernel_path).expect("reading the kernel");
    let initrd = files
        .get(1)
        .map(|p| std::fs::read(p).expect("reading the initrd"));
    let ram: u64 = std::env::var("TM_RAM_MIB")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1024)
        << 20;
    let seconds: Option<u64> = std::env::var("TM_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok());

    let engine = InterpEngine;
    let mem = engine.new_ram(ram, Virt::ram_regions(ram));
    let start = Instant::now();
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || start.elapsed().as_nanos() as u64);
    let epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut virt = Virt::new(mem.clone(), ram, 1, clock, epoch);
    // a virtio disk from TM_DISK, served between runs
    let mut disk = std::env::var_os("TM_DISK")
        .map(|p| MemDisk(std::fs::read(p).expect("reading the disk image")));
    if let Some(d) = &disk {
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            d.0.len() as u64,
            Arc::new(Signal::default()),
            bar,
            false,
        )));
    }
    let st = virt
        .boot_linux(&kernel, initrd.as_deref(), &bootargs)
        .expect("booting");
    if let Some(p) = std::env::var_os("TM_DUMP_DTB") {
        std::fs::write(p, virt.device_tree(&bootargs, None)).expect("writing the device tree");
    }
    let mut vcpu = engine.new_vcpu(VcpuId(0), mem, st);

    // the terminal's input, by a thread
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut b = [0u8; 256];
        while let Ok(n) = stdin.read(&mut b) {
            if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut stdout = std::io::stdout();
    let kicker = vcpu.kicker();
    // stop the processor every 20 ms, to show what the guest wrote and to take the terminal's input (a stop that
    // lands while it is out only makes its next run return early)
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(20));
            kicker.kick(tm_engine_api::KickReason::Stop);
        }
    });
    let begun = Instant::now();
    let mut running = Duration::ZERO;
    loop {
        let t0 = Instant::now();
        let exit = vcpu.run(&mut Port {
            virt: &mut virt,
            k: 0,
        });
        running += t0.elapsed();
        if let Some(d) = disk.as_mut() {
            let m = virt.mem.clone();
            for f in virt.pci.functions.iter_mut() {
                if let Function::Blk(b) = f {
                    let reqs = b.take_requests(&m);
                    if !reqs.is_empty() {
                        let done: Vec<_> = reqs.iter().map(|r| execute(r, &m, d).0).collect();
                        b.complete(&m, &done, &mut NoMsi);
                    }
                }
            }
            virt.changed();
        }
        if !virt.uart.out.is_empty() {
            stdout.write_all(&virt.uart.out).unwrap();
            stdout.flush().unwrap();
            virt.uart.out.clear();
        }
        while let Ok(b) = rx.try_recv() {
            virt.uart.input(&b);
            virt.changed();
            if std::env::var_os("TM_DEBUG").is_some() {
                eprintln!(
                    "[input {} bytes; uart irq {}; line {}]",
                    b.len(),
                    virt.uart.irq(),
                    virt.irq_pending(0)
                );
            }
        }
        match exit {
            Exit::Stopped => {}
            Exit::Halted => {
                // waiting for an interrupt: sleep until the next timer (or a moment, for the terminal)
                let now = virt.now();
                let until = virt.next_timer_ns(0).unwrap_or(now + 10_000_000);
                let ns = until.saturating_sub(now).min(10_000_000);
                std::thread::sleep(Duration::from_nanos(ns));
            }
            Exit::Shutdown => {
                eprintln!("\n[shutdown]");
                break;
            }
            Exit::Unsupported { rip, what } => {
                let st = vcpu.state();
                eprintln!("\n[unsupported at {rip:#x}: {what}]\n{st:x?}");
                break;
            }
        }
        if virt.power.is_some() {
            eprintln!("\n[power: {:?}]", virt.power);
            break;
        }
        if seconds.is_some_and(|s| begun.elapsed().as_secs() >= s) {
            eprintln!("\n[stopped after {} s]", begun.elapsed().as_secs());
            break;
        }
    }
    if std::env::var_os("TM_DEBUG").is_some() {
        let st = vcpu.state();
        eprintln!(
            "[{}]",
            virt.gic.describe(0, 32 + tm_platform_arm64_virt::irq::UART)
        );
        eprintln!("[{}]", virt.describe_line(0));
        eprintln!(
            "[uart irq {}; daif {:#x}; pc {:#x}; activity {:?}]",
            virt.uart.irq(),
            st.pstate.daif,
            st.pc,
            st.activity
        );
    }
    let secs = begun.elapsed().as_secs_f64();
    eprintln!(
        "[{} instructions in {:.1} s, {:.1} s of it running: {:.1} million a second while running]",
        vcpu.steps,
        secs,
        running.as_secs_f64(),
        vcpu.steps as f64 / running.as_secs_f64() / 1e6
    );
}
