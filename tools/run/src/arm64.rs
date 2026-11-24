//! The arm64 virt machine on the terminal (its serial port is the PL011).

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use tm_devices::virtio::scsi::VirtioScsi;
use tm_devices::virtio::{VirtioBlk, VirtioNet};
use tm_devices::{Disk, Signal};
use tm_engine_api::{Engine, VcpuId};
use tm_isa_arm64::Arm64;
use tm_isa_arm64::engine::{FnEngine, HOT, InterpEngine};
use tm_platform_arm64_virt::Virt;
use tm_platform_arm64_virt::pci::{BootKind, Function, NoMsi, boot_order};
use tm_vmm::smp::Smp;

use crate::{Args, EngineKind, Network, Screen};

/// The runtime functions arm64's translated code imports, in the order its emitter declares them
/// (`tm_isa_arm64::engine::lower::RT_IMPORTS`).
fn imports() -> tm_wasm_host::Imports {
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

pub fn run(a: Args) {
    match a.engine {
        EngineKind::Fn => {
            let engine = FnEngine::new(
                Box::new(|bytes| {
                    Arc::new(tm_wasm_host::WasmtimeSpace::new(bytes, imports()))
                        as Arc<dyn tm_engine::host::Space>
                }),
                a.hot.unwrap_or(HOT),
            );
            go(engine, a, |v| {
                eprintln!("[{}]", v.stats);
                v.steps
            })
        }
        EngineKind::Interp => go(InterpEngine::default(), a, |v| v.steps),
    }
}

fn go<E: Engine<Isa = Arm64> + Sync>(engine: E, a: Args, steps_of: fn(&E::Vcpu) -> u64) {
    let bootargs = a
        .append
        .clone()
        .unwrap_or_else(|| "console=ttyAMA0 earlycon=pl011,0x9000000".to_string());
    let ram = a.mem_mib << 20;
    let code_len = a.firmware.as_ref().map_or(0, |f| f.len() as u64);
    let mem = engine.new_ram(ram + code_len, Virt::regions(ram, code_len));
    let start = Instant::now();
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || start.elapsed().as_nanos() as u64);
    let epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut virt = Virt::new(mem.clone(), ram, a.cpus, clock, epoch);
    let signal = Arc::new(Signal::default());

    // the disks (virtio), the seed after them, the CD/DVD drives (a virtio SCSI host each), the network card, the
    // screen
    let mut disks: Vec<Box<dyn Disk + Send>> = Vec::new();
    for p in &a.disks {
        let (d, bytes) = crate::open_disk(p);
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            bytes,
            signal.clone(),
            bar,
            false,
        )));
        disks.push(d);
    }
    if let Some(dir) = &a.seed {
        let volume = crate::seed_volume(dir);
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Blk(VirtioBlk::new(
            volume.len() as u64,
            signal.clone(),
            bar,
            true,
        )));
        disks.push(Box::new(tm_devices::ReadOnlyDisk(volume)));
    }
    let mut cds: Vec<Box<dyn Disk + Send>> = Vec::new();
    for p in &a.cds {
        let (d, bytes) = crate::open_cd(p);
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Scsi(VirtioScsi::new(
            Some(bytes),
            signal.clone(),
            bar,
        )));
        cds.push(d);
    }
    let order = boot_order(
        &[BootKind::Cdrom, BootKind::Disk, BootKind::Network],
        &virt.pci.functions,
        a.disks.len(),
    );
    virt.fw_cfg
        .file("bootorder", tm_devices::fw_cfg::Content::Bytes(order));
    let mut network = a.nic.then(|| {
        let bar = virt.pci.next_bar();
        virt.pci.add(Function::Net(VirtioNet::new(
            crate::MAC,
            bar,
            Arc::new(|| {}),
        )));
        Network::new()
    });
    if let Some(s) = a.screen {
        assert!(
            s == Screen::Virtio,
            "the arm64 machine's screen is a virtio GPU"
        );
        let bar = virt.pci.next_bar();
        virt.pci
            .add(Function::Gpu(tm_devices::virtio::VirtioGpu::new(
                bar, 1280, 800, false,
            )));
    }

    let st = match &a.firmware {
        Some(code) => {
            mem.write(tm_platform_arm64_virt::map::FLASH0, code)
                .expect("the firmware fits");
            let vars = a.vars.as_ref().unwrap().1.clone();
            virt.boot_firmware(vars).expect("starting the firmware")
        }
        None => virt
            .boot_linux(a.kernel.as_ref().unwrap(), a.initrd.as_deref(), &bootargs)
            .expect("booting"),
    };
    if std::env::var_os("TM_TRACE_FLASH").is_some() {
        virt.flash_trace = Some(Default::default());
    }
    if let Some(p) = std::env::var_os("TM_DUMP_DTB") {
        std::fs::write(p, virt.device_tree(&bootargs, None)).expect("writing the device tree");
    }
    let cpus = a.cpus;
    let smp = Arc::new(Smp::new(virt, cpus));
    let steps = Arc::new(AtomicU64::new(0));
    let input = crate::terminal();
    let mut power_at = a.power_at;
    let mut silence = crate::Silence::new();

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
        if !disks.is_empty() || !cds.is_empty() {
            let (smp, mem, signal) = (&smp, mem.clone(), signal.clone());
            let (disks, cds) = (&mut disks, &mut cds);
            s.spawn(move || {
                let list: Vec<&mut dyn Disk> = disks
                    .iter_mut()
                    .map(|d| &mut **d as &mut dyn Disk)
                    .collect();
                let cds: Vec<Option<&mut dyn Disk>> = cds
                    .iter_mut()
                    .map(|c| Some(&mut **c as &mut dyn Disk))
                    .collect();
                let r = tm_vmm::files::serve(&**smp, &mem, list, cds, None, &signal, |e| {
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
            let out = smp.with_machine(|v| {
                let typed: Vec<u8> = input.try_iter().collect();
                // (Ctrl-\ sends a break: with the next key, a Magic SysRq request to the guest's console)
                for (k, part) in typed.split(|c| *c == 0x1c).enumerate() {
                    if k > 0 {
                        v.uart.input_break();
                    }
                    v.uart.input(part);
                }
                if let Some(net) = network.as_mut() {
                    let mem = v.mem.clone();
                    if let Some(Function::Net(n)) = v
                        .pci
                        .functions
                        .iter_mut()
                        .find(|f| matches!(f, Function::Net(_)))
                    {
                        let n = std::cell::RefCell::new(n);
                        net.exchange(
                            || n.borrow_mut().take(),
                            |f| n.borrow_mut().receive(f, &mem, &mut NoMsi),
                        );
                    }
                }
                v.console_output()
            });
            if !out.is_empty() {
                stdout.write_all(&out).unwrap();
                stdout.flush().unwrap();
                silence.heard();
            }
            if let Some(quiet) = silence.due() {
                eprintln!(
                    "\n[no console output for {quiet} s, at {:.0} s]\n{}",
                    begun.elapsed().as_secs_f64(),
                    smp.describe()
                );
            }
            if power_at.is_some_and(|t| begun.elapsed().as_secs() >= t) {
                power_at = None;
                eprintln!("\n[the power button]");
                smp.with_machine(|v| v.power_button());
            }
            if a.seconds.is_some_and(|t| begun.elapsed().as_secs() >= t) {
                eprintln!("\n[stopped after {} s]", begun.elapsed().as_secs());
                // (paused first: every processor comes out of its vCPU and leaves its state for the diagnosis)
                smp.pause();
                std::thread::sleep(Duration::from_millis(200));
                eprintln!("{}", smp.describe());
                if let Some(t) = smp.machine().flash_trace.take() {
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
    if let Some((p, _)) = &a.vars {
        let dirty = smp
            .machine()
            .flash
            .as_mut()
            .map(|f| f.take_dirty())
            .unwrap_or_default();
        crate::write_vars(p, dirty);
    }
    let secs = begun.elapsed().as_secs_f64();
    let n = steps.load(Ordering::SeqCst);
    eprintln!("\n[end: {:?}]", smp.end());
    eprintln!(
        "[{n} instructions by the reference in {secs:.1} s: {:.1} million a second]",
        n as f64 / secs / 1e6
    );
}
