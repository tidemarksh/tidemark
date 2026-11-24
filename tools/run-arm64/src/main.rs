//! Boot an arm64 Linux kernel natively on the arm64 virt machine, the serial port (PL011) on the terminal, with
//! the scheduler the browser uses (`tm_vmm::arm64`): a thread per processor, one that looks at the devices every
//! millisecond, one that serves the disk.
//!
//! ```sh
//! cargo run --release -p tm-run-arm64 -- <Image> [initrd] [-- bootargs...]
//! TM_FIRMWARE=QEMU_EFI.fd TM_VARS=QEMU_VARS.fd cargo run --release -p tm-run-arm64
//! ```
//!
//! `TM_RAM_MIB` sets the RAM (default 1024), `TM_CPUS` the processors (default 1), `TM_DISK` a raw disk image
//! (a virtio disk; the file is written), `TM_CDROM` a CD/DVD image (booted first), `TM_SEED` a directory whose files make a cloud-init seed disk (read only),
//! `TM_FIRMWARE` and `TM_VARS` the UEFI firmware and its variable store (the store is not written back),
//! `TM_NIC` adds a network card on a network of its own (DHCP and DNS from tm-netstack's services, no internet),
//! `TM_SECONDS` stops the run after that many seconds, `TM_POWER_AT` presses the power button after that many,
//! `TM_DUMP_DTB` writes the device tree to a file. A Ctrl-\ in the input is a break on the serial line (the next
//! key a Magic SysRq request). `TM_ENGINE=fn` runs guest code translated to wasm (under
//! wasmtime; `TM_HOT` sets how often an entry is reached before its function is translated), instead of the
//! interpreter.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use tm_devices::virtio::{VirtioBlk, VirtioNet};
use tm_devices::{Disk, Signal};
use tm_engine_api::{Engine, VcpuId};
use tm_isa_arm64::Arm64;
use tm_isa_arm64::engine::{FnEngine, HOT, InterpEngine};
use tm_platform_arm64_virt::Virt;
use tm_platform_arm64_virt::pci::Function;
use tm_vmm::arm64::Smp;

/// A disk image in a file, read and written in place.
struct FileDisk(std::fs::File);

impl Disk for FileDisk {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.0.read_exact_at(buf, offset)
    }
    fn write(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.0.write_all_at(data, offset)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.sync_data()
    }
    fn write_zeroes(&mut self, offset: u64, len: u64, _unmap: bool) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        let zeros = vec![0u8; 1 << 20];
        let mut at = 0;
        while at < len {
            let n = (len - at).min(zeros.len() as u64) as usize;
            self.0.write_all_at(&zeros[..n], offset + at)?;
            at += n as u64;
        }
        Ok(())
    }
    fn discard(&mut self, _offset: u64, _len: u64) -> std::io::Result<()> {
        Ok(())
    }
}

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

/// The runtime functions arm64's translated code imports, in the order its emitter declares them
/// (`tm_isa_arm64::engine::emit::RT_IMPORTS`).
fn arm64_imports() -> tm_wasm_host::Imports {
    use tm_isa_arm64::engine::rt::*;
    use tm_wasm_host::wasmtime::Func;
    Arc::new(|store| {
        vec![
            Func::wrap(&mut *store, |a: i64, f: i32| {
                rta_load(a as u64, f as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64, f: i32, v: i64| {
                rta_store(a as u64, f as u32, v as u64)
            })
            .into(),
            Func::wrap(&mut *store, |k: i32, a: i64, b: i64, r: i64| {
                rta_flags(k as u32, a as u64, b as u64, r as u64) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64| rta_slot(a as u64)).into(),
            Func::wrap(&mut *store, |a: i64, f: i32| {
                rta_ldx(a as u64, f as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64, f: i32, lo: i64, hi: i64| {
                rta_stx(a as u64, f as u32, lo as u64, hi as u64) as i32
            })
            .into(),
            Func::wrap(&mut *store, || rta_clrex()).into(),
            Func::wrap(&mut *store, |a: i64, b: i64, s: i32| {
                rta_mulh(a as u64, b as u64, s as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64| rta_dczva(a as u64)).into(),
            Func::wrap(&mut *store, |i: i32| rta_mrs(i as u32) as i64).into(),
            Func::wrap(&mut *store, |op: i32, v: i64| rta_daif(op as u32, v as u64)).into(),
            Func::wrap(&mut *store, |i: i32, pc: i64| rta_fp(i as u32, pc as u64)).into(),
            Func::wrap(&mut *store, |i: i32, v: i64| rta_msr(i as u32, v as u64)).into(),
        ]
    })
}

fn main() {
    match std::env::var("TM_ENGINE").as_deref() {
        Ok("fn") => {
            let hot = env("TM_HOT").unwrap_or(HOT);
            let engine = FnEngine::new(
                Box::new(|bytes| {
                    Arc::new(tm_wasm_host::WasmtimeSpace::new(bytes, arm64_imports()))
                        as Arc<dyn tm_engine::host::Space>
                }),
                hot,
            );
            boot(engine, |v| {
                eprintln!("[{}]", v.stats);
                v.steps
            })
        }
        Ok("interp") | Err(_) => boot(InterpEngine::default(), |v| v.steps),
        Ok(other) => panic!("TM_ENGINE: {other}? (interp or fn)"),
    }
}

fn boot<E: Engine<Isa = Arm64> + Sync>(engine: E, steps_of: fn(&E::Vcpu) -> u64) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let files = &args[..split];
    let bootargs = if split < args.len() {
        args[split + 1..].join(" ")
    } else {
        "console=ttyAMA0 earlycon=pl011,0x9000000".to_string()
    };
    let firmware =
        std::env::var_os("TM_FIRMWARE").map(|p| std::fs::read(p).expect("reading the firmware"));
    let vars =
        std::env::var_os("TM_VARS").map(|p| std::fs::read(p).expect("reading the variable store"));
    if firmware.is_none() && files.is_empty() {
        eprintln!(
            "usage: tm-run-arm64 <Image> [initrd] [-- bootargs...], or TM_FIRMWARE=... TM_VARS=... tm-run-arm64"
        );
        std::process::exit(2);
    }
    let kernel = files
        .first()
        .map(|p| std::fs::read(p).expect("reading the kernel"))
        .unwrap_or_default();
    let initrd = files
        .get(1)
        .map(|p| std::fs::read(p).expect("reading the initrd"));
    let ram: u64 = env::<u64>("TM_RAM_MIB").unwrap_or(1024) << 20;
    let cpus: usize = env("TM_CPUS").unwrap_or(1);
    let seconds: Option<u64> = env("TM_SECONDS");
    let mut power_at: Option<u64> = env("TM_POWER_AT");

    let code_len = firmware.as_ref().map_or(0, |f| f.len() as u64);
    let mem = engine.new_ram(ram + code_len, Virt::regions(ram, code_len));
    let start = Instant::now();
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || start.elapsed().as_nanos() as u64);
    let epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut virt = Virt::new(mem.clone(), ram, cpus, clock, epoch);
    let signal = Arc::new(Signal::default());
    let mut disks: Vec<Box<dyn Disk>> = Vec::new();
    if let Some(p) = std::env::var_os("TM_DISK") {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p)
            .expect("opening the disk image");
        let bytes = f.metadata().unwrap().len();
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            bytes,
            signal.clone(),
            bar,
            false,
        )));
        disks.push(Box::new(FileDisk(f)));
    }
    if let Some(dir) = std::env::var_os("TM_SEED") {
        let mut seed: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .expect("reading the seed's directory")
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        seed.sort();
        let list: Vec<(&str, &[u8])> = seed
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        let volume = tm_devices::fat::volume("cidata", &list).expect("making the seed's volume");
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            volume.len() as u64,
            signal.clone(),
            bar,
            true,
        )));
        disks.push(Box::new(MemDisk(volume)));
    }
    // a CD/DVD drive with an image (a virtio SCSI host), which the firmware boots before the disks
    let mut cd: Option<FileDisk> = None;
    if let Some(p) = std::env::var_os("TM_CDROM") {
        let f = std::fs::File::open(p).expect("opening the CD/DVD image");
        let bytes = f.metadata().unwrap().len();
        let bar = virt.pci.next_bar();
        virt.pci
            .add(Function::Scsi(tm_devices::virtio::scsi::VirtioScsi::new(
                Some(bytes),
                signal.clone(),
                bar,
            )));
        cd = Some(FileDisk(f));
        use tm_platform_arm64_virt::pci::{BootKind, boot_order};
        let guest_disks = virt
            .pci
            .functions
            .iter()
            .filter(|f| matches!(f, Function::Blk(_)))
            .count()
            - std::env::var_os("TM_SEED").is_some() as usize;
        let order = boot_order(
            &[BootKind::Cdrom, BootKind::Disk],
            &virt.pci.functions,
            guest_disks,
        );
        virt.fw_cfg
            .file("bootorder", tm_devices::fw_cfg::Content::Bytes(order));
    }
    let mut services = std::env::var_os("TM_NIC").map(|_| {
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Net(VirtioNet::new(
            [0x52, 0x54, 0, 0x12, 0x34, 0x56],
            bar,
            Arc::new(|| {}),
        )));
        let config = tm_netstack::Config {
            subnet: std::net::Ipv4Addr::new(10, 0, 2, 0),
            prefix: 24,
            mac: tm_netstack::gateway_mac("native"),
        };
        tm_netstack::Services::new(config, Vec::new(), epoch * 1000)
    });
    let st = match &firmware {
        Some(code) => {
            mem.write(tm_platform_arm64_virt::map::FLASH0, code)
                .expect("the firmware fits");
            virt.boot_firmware(
                vars.clone()
                    .expect("TM_VARS: the firmware's variable store"),
            )
            .expect("starting the firmware")
        }
        None => virt
            .boot_linux(&kernel, initrd.as_deref(), &bootargs)
            .expect("booting"),
    };
    if std::env::var_os("TM_TRACE_FLASH").is_some() {
        virt.flash_trace = Some(Default::default());
    }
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
                    steps_of(&vcpu)
                } else {
                    smp.run_ap(k, |st| engine.new_vcpu(VcpuId(k as u32), mem.clone(), st))
                        .map_or(0, |v| steps_of(&v))
                };
                steps.fetch_add(n, Ordering::SeqCst);
            });
        }
        // the disks
        if !disks.is_empty() || cd.is_some() {
            let (smp, mem, signal) = (&smp, mem.clone(), signal.clone());
            let disks = &mut disks;
            s.spawn(move || {
                let list: Vec<&mut dyn Disk> = disks
                    .iter_mut()
                    .map(|d| &mut **d as &mut dyn Disk)
                    .collect();
                let cds: Vec<Option<&mut dyn Disk>> = cd
                    .as_mut()
                    .map(|c| c as &mut dyn Disk)
                    .into_iter()
                    .map(Some)
                    .collect();
                let r = tm_vmm::disk::serve(&**smp, &mem, list, cds, None, &signal, |e| {
                    eprintln!("[disk: {e}]")
                });
                if let Err(e) = r {
                    eprintln!("[disk: {e}]");
                }
            });
        }
        // the devices: every millisecond
        let mut stdout = std::io::stdout();
        while !smp.stopped() {
            smp.poll();
            let now_ms = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            let out = smp.with_machine(|v| {
                while let Ok(b) = rx.try_recv() {
                    // (Ctrl-\ sends a break: with the next key, a Magic SysRq request to the guest's console)
                    for (k, part) in b.split(|c| *c == 0x1c).enumerate() {
                        if k > 0 {
                            v.uart.input_break();
                        }
                        v.uart.input(part);
                    }
                }
                // the network: the card's frames to the services, theirs to the card
                if let Some(sv) = services.as_mut() {
                    let mem = v.mem.clone();
                    if let Some(Function::Net(n)) = v
                        .pci
                        .functions
                        .iter_mut()
                        .find(|f| matches!(f, Function::Net(_)))
                    {
                        while let Some(f) = n.take() {
                            sv.input(&f, now_ms);
                        }
                        sv.poll(now_ms);
                        while let Some(f) = sv.output() {
                            n.receive(&f, &mem, &mut tm_platform_arm64_virt::pci::NoMsi);
                        }
                    }
                }
                std::mem::take(&mut v.uart.out)
            });
            if !out.is_empty() {
                stdout.write_all(&out).unwrap();
                stdout.flush().unwrap();
            }
            if power_at.is_some_and(|t| begun.elapsed().as_secs() >= t) {
                power_at = None;
                eprintln!("\n[the power button]");
                smp.with_machine(|v| v.power_button());
            }
            if seconds.is_some_and(|t| begun.elapsed().as_secs() >= t) {
                eprintln!("\n[stopped after {} s]", begun.elapsed().as_secs());
                // (paused first: every processor comes out of its vCPU and leaves its state for the diagnosis)
                smp.pause();
                std::thread::sleep(Duration::from_millis(200));
                eprintln!("{}", smp.describe());
                if let Some(t) = smp.virt().flash_trace.take() {
                    let mut by_count: Vec<_> = t.into_iter().collect();
                    by_count.sort_by_key(|e| std::cmp::Reverse(e.1));
                    for ((write, off, v), n) in by_count.iter().take(30) {
                        eprintln!(
                            "flash {} {off:#x} {v:#x}: {n}",
                            if *write { "write" } else { "read" }
                        );
                    }
                }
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
}
