//! Boot an arm64 Linux kernel natively on the arm64 virt machine, the serial port (PL011) on the terminal, with
//! the scheduler the browser uses (`tm_vmm::arm64`): a thread per processor, one that looks at the devices every
//! millisecond, one that serves the disk.
//!
//! ```sh
//! cargo run --release -p tm-run-arm64 -- <Image> [initrd] [-- bootargs...]
//! ```
//!
//! `TM_RAM_MIB` sets the RAM (default 1024), `TM_CPUS` the processors (default 1), `TM_DISK` a raw disk image
//! (a virtio disk, in memory; written back when `TM_DISK_WRITE` is set), `TM_SECONDS` stops the run after that
//! many seconds, `TM_DUMP_DTB` writes the device tree to a file.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use tm_devices::virtio::VirtioBlk;
use tm_devices::{Disk, Signal};
use tm_engine_api::{Engine, VcpuId};
use tm_engine_arm64::InterpEngine;
use tm_platform_arm64_virt::Virt;
use tm_platform_arm64_virt::pci::Function;
use tm_vmm::arm64::Smp;

/// A disk image held in memory.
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

fn env<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|s| s.parse().ok())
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
    let ram: u64 = env::<u64>("TM_RAM_MIB").unwrap_or(1024) << 20;
    let cpus: usize = env("TM_CPUS").unwrap_or(1);
    let seconds: Option<u64> = env("TM_SECONDS");

    let engine = InterpEngine;
    let mem = engine.new_ram(ram, Virt::ram_regions(ram));
    let start = Instant::now();
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || start.elapsed().as_nanos() as u64);
    let epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut virt = Virt::new(mem.clone(), ram, cpus, clock, epoch);
    let disk_path = std::env::var_os("TM_DISK");
    let mut disk = disk_path
        .as_ref()
        .map(|p| MemDisk(std::fs::read(p).expect("reading the disk image")));
    let signal = Arc::new(Signal::default());
    if let Some(d) = &disk {
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            d.0.len() as u64,
            signal.clone(),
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
    let smp = Arc::new(Smp::new(virt, cpus));
    let steps = Arc::new(AtomicU64::new(0));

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

    let begun = Instant::now();
    std::thread::scope(|s| {
        for k in 0..cpus {
            let (smp, engine, mem, steps) = (&smp, &engine, mem.clone(), steps.clone());
            let first = (k == 0).then(|| st.clone());
            s.spawn(move || {
                let n = if let Some(st) = first {
                    let mut vcpu = engine.new_vcpu(VcpuId(0), mem, st);
                    smp.run(0, &mut vcpu);
                    vcpu.steps
                } else {
                    smp.run_ap(k, |st| engine.new_vcpu(VcpuId(k as u32), mem.clone(), st))
                        .map_or(0, |v| v.steps)
                };
                steps.fetch_add(n, Ordering::SeqCst);
            });
        }
        // the disk
        if let Some(d) = disk.as_mut() {
            let (smp, mem, signal) = (&smp, mem.clone(), signal.clone());
            s.spawn(move || {
                let r = tm_vmm::disk::serve(
                    &**smp,
                    &mem,
                    vec![d as &mut dyn Disk],
                    Vec::new(),
                    None,
                    &signal,
                    |e| eprintln!("[disk: {e}]"),
                );
                if let Err(e) = r {
                    eprintln!("[disk: {e}]");
                }
            });
        }
        // the devices: every millisecond
        let mut stdout = std::io::stdout();
        while !smp.stopped() {
            smp.poll();
            let out = smp.with_machine(|v| {
                while let Ok(b) = rx.try_recv() {
                    v.uart.input(&b);
                }
                std::mem::take(&mut v.uart.out)
            });
            if !out.is_empty() {
                stdout.write_all(&out).unwrap();
                stdout.flush().unwrap();
            }
            if seconds.is_some_and(|t| begun.elapsed().as_secs() >= t) {
                eprintln!("\n[stopped after {} s]", begun.elapsed().as_secs());
                smp.finish(tm_vmm::End::Interrupted);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    eprintln!("\n[end: {:?}]", smp.end());
    let secs = begun.elapsed().as_secs_f64();
    let n = steps.load(Ordering::SeqCst);
    eprintln!(
        "[{n} instructions in {secs:.1} s: {:.1} million a second]",
        n as f64 / secs / 1e6
    );
    if let (Some(d), Some(p)) = (&disk, &disk_path)
        && std::env::var_os("TM_DISK_WRITE").is_some()
    {
        std::fs::write(p, &d.0).expect("writing the disk image back");
    }
}
