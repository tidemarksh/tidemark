//! A machine of any kind on the terminal: built from the command line's configuration by its crate
//! ([`tm_machine::Build`]), its serial console on the terminal, run by the scheduler the browser uses.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tm_devices::{Disk, Signal};
use tm_engine::interp::InterpEngine;
use tm_engine::translator::Translator;
use tm_engine_api::{Engine, VcpuId};
use tm_machine::{Boot, BootKind, Build, Config, Files, Front, Host, Nic};
use tm_vmm::End;
use tm_vmm::smp::Smp;

use crate::{Args, EngineKind, Network, Screen};

struct TermHost {
    start: Instant,
    input: Mutex<Receiver<u8>>,
    /// when the console last wrote
    heard: Arc<AtomicU64>,
    /// Ctrl-\ came: the next key is a Magic SysRq request (`sysrq` holds it, plus 0x100, for the device loop)
    break_next: bool,
    sysrq: Arc<AtomicU32>,
}

impl Host for TermHost {
    fn clock(&self) -> tm_machine::Clock {
        let start = self.start;
        Arc::new(move || start.elapsed().as_nanos() as u64)
    }
    fn wall_ns(&mut self) -> u64 {
        crate::now_ms() * 1_000_000
    }
    fn console_out(&mut self, b: &[u8]) {
        use std::io::Write;
        self.heard.store(crate::now_ms(), SeqCst);
        let mut o = std::io::stdout();
        let _ = o.write_all(b);
        let _ = o.flush();
    }
    fn console_in(&mut self, buf: &mut [u8]) -> usize {
        let rx = self.input.lock().unwrap();
        let mut n = 0;
        while n < buf.len() {
            match rx.try_recv() {
                Ok(0x1c) => self.break_next = true,
                Ok(b) if self.break_next => {
                    self.break_next = false;
                    self.sysrq.store(0x100 | b as u32, SeqCst);
                }
                Ok(b) => {
                    buf[n] = b;
                    n += 1;
                }
                Err(_) => break,
            }
        }
        n
    }
    fn random(&mut self) -> u64 {
        // (not for security: development only)
        let t = self.start.elapsed().as_nanos() as u64;
        t.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17)
    }
    fn firmware_log(&mut self, line: &str) {
        if std::env::var_os("TM_FIRMWARE_LOG").is_some() {
            eprintln!("[firmware] {line}");
        }
    }
}

/// Run the machine kind `M`, with the engine the command line asks for (`T`: its instruction set's translating
/// engine, `I`: its interpreting one).
pub fn run<M, T, I>(a: Args)
where
    M: Build + Front + Files,
    T: Translator<Isa = M::Isa> + Sync,
    I: tm_engine::interp::Interpret<Isa = M::Isa>,
{
    if a.info {
        println!("{}", serde_json::to_string_pretty(&M::info()).unwrap());
        return;
    }
    match a.engine {
        EngineKind::Translate => {
            let engine = T::make(
                Box::new(|bytes| {
                    Arc::new(tm_wasm_host::WasmtimeSpace::new(
                        bytes,
                        tm_wasm_host::runtime_imports(T::runtime()),
                    )) as Arc<dyn tm_engine::host::Space>
                }),
                a.hot.unwrap_or(T::HOT),
            );
            if let Some(ns) = a.idle_after {
                engine.set_idle(ns);
            }
            if let Some(n) = a.return_above {
                engine.set_return_above(n);
            }
            go::<M, _>(engine, a, None, |v| {
                eprintln!("[{}]", T::report(v));
                T::steps(v)
            })
        }
        EngineKind::Interp => {
            let engine = InterpEngine::<I>::default();
            let at = engine.at.clone();
            go::<M, _>(engine, a, Some(at), |v| v.steps)
        }
    }
}

fn go<M, E>(
    engine: E,
    a: Args,
    at: Option<Arc<[AtomicU64; tm_engine::interp::PLACES]>>,
    steps_of: fn(&E::Vcpu) -> u64,
) where
    M: Build + Front + Files,
    E: Engine<Isa = M::Isa> + Sync,
{
    let mut silence = crate::Silence::new();
    let sysrq = Arc::new(AtomicU32::new(0));
    let host = Box::new(TermHost {
        start: Instant::now(),
        input: Mutex::new(crate::terminal()),
        heard: silence.marker(),
        break_next: false,
        sysrq: sysrq.clone(),
    });
    let signal = Arc::new(Signal::default());

    // the disks, the seed after them, the CD/DVD drives, the network card
    let mut disks: Vec<Box<dyn Disk + Send>> = Vec::new();
    let mut sizes = Vec::new();
    for p in &a.disks {
        let (d, bytes) = crate::open_disk(p);
        disks.push(d);
        sizes.push(bytes);
    }
    let seed = a.seed.as_ref().map(|dir| crate::seed_volume(dir));
    let seed_size = seed.as_ref().map(|v| v.len() as u64);
    if let Some(v) = seed {
        disks.push(Box::new(tm_devices::ReadOnlyDisk(v)));
    }
    let mut cds: Vec<Box<dyn Disk + Send>> = Vec::new();
    let mut cd_sizes = Vec::new();
    for p in &a.cds {
        let (d, bytes) = crate::open_cd(p);
        cds.push(d);
        cd_sizes.push(Some(bytes));
    }
    let code = a.firmware.clone().unwrap_or_default();
    let vars = a.vars.as_ref().map(|v| v.1.clone()).unwrap_or_default();
    let append = a.append.clone().unwrap_or_else(|| M::KERNEL_CONSOLE.into());
    let boot = match &a.kernel {
        None => Boot::Firmware {
            code: &code,
            vars: &vars,
        },
        Some(kernel) => Boot::Kernel {
            kernel,
            initrd: a.initrd.as_deref().unwrap_or_default(),
            cmdline: &append,
        },
    };
    let info = M::info();
    let cpu_model = a
        .cpu_model
        .clone()
        .unwrap_or_else(|| info.cpu_model.to_string());
    if !info.cpu_models.contains(&cpu_model.as_str()) {
        eprintln!(
            "the CPU model {cpu_model:?} is not one of {:?}",
            info.cpu_models
        );
        std::process::exit(2);
    }
    let cfg = Config {
        cpus: a.cpus,
        cpu_model,
        ram: a.mem_mib << 20,
        disks: sizes,
        seed: seed_size,
        cds: cd_sizes,
        boot_order: vec![BootKind::Cdrom, BootKind::Disk, BootKind::Network],
        nics: if a.nic {
            vec![Nic {
                mac: crate::MAC,
                wake: Arc::new(|| {}),
            }]
        } else {
            Vec::new()
        },
        fw_cfg: Vec::new(),
        oem_strings: Vec::new(),
        vulkan: false,
        screen: match a.screen {
            None => tm_machine::Screen::None,
            Some(Screen::Vga) => tm_machine::Screen::Vga,
            Some(Screen::Virtio) => tm_machine::Screen::VirtioGpu,
        },
        // (a fixed ID: the terminal's machine is always the same one)
        id: "tm-run".into(),
        boot,
        signal: signal.clone(),
    };
    let (backing, regions) = M::memory(&cfg);
    let mem = engine.new_ram(backing, regions);
    let (machine, first, line) =
        M::build(cfg, mem.clone(), host).unwrap_or_else(|e| panic!("boot: {e}"));
    eprintln!("[{line}]");
    let cpus = a.cpus;
    let smp = Arc::new(Smp::new(machine, cpus));
    let steps = Arc::new(AtomicU64::new(0));
    let mut network = a.nic.then(Network::new);
    let mut power_at = a.power_at;
    let t0 = Instant::now();
    std::thread::scope(|s| {
        for k in 0..cpus {
            let (smp, engine, mem, steps) = (&smp, &engine, mem.clone(), steps.clone());
            let first = (k == 0).then(|| first.clone());
            s.spawn(move || {
                let n = if let Some(st) = first {
                    let mut v = engine.new_vcpu(VcpuId(0), mem, st);
                    smp.run(0, &mut v);
                    steps_of(&v)
                } else {
                    smp.run_ap(k, |st| engine.new_vcpu(VcpuId(k as u32), mem.clone(), st))
                        .map_or(0, |v| steps_of(&v))
                };
                steps.fetch_add(n, SeqCst);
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
                    eprintln!("[disk] {e}")
                });
                if let Err(e) = r {
                    eprintln!("[disk] the last flush failed: {e}");
                }
            });
        }
        // the devices: every millisecond
        let show = std::env::var_os("TM_WHERE").is_some();
        let mut shown = Instant::now();
        while !smp.stopped() {
            smp.poll();
            if let Some(net) = network.as_mut() {
                smp.with_machine(|m| {
                    let mut out = Vec::new();
                    net.exchange(|| Front::nic_take(m, 0), |f| out.push(f.to_vec()));
                    for f in out {
                        Front::nic_receive(m, 0, &f);
                    }
                });
            }
            if show && shown.elapsed() >= Duration::from_secs(5) {
                shown = Instant::now();
                if let Some(at) = &at {
                    let w: Vec<String> = at[..cpus]
                        .iter()
                        .map(|a| format!("{:#x}", a.load(SeqCst)))
                        .collect();
                    eprintln!(
                        "[where] {:.0} s: {}",
                        t0.elapsed().as_secs_f64(),
                        w.join(" ")
                    );
                }
            }
            if power_at.is_some_and(|t| t0.elapsed().as_secs() >= t) {
                power_at = None;
                eprintln!("\n[the power button]");
                smp.with_machine(|m| Front::power_button(m));
            }
            let k = sysrq.swap(0, SeqCst);
            if k != 0 {
                eprintln!("\n[Magic SysRq {:?} on the serial line]", (k as u8) as char);
                smp.with_machine(|m| Front::sysrq(m, k as u8));
            }
            if let Some(quiet) = silence.due() {
                eprintln!(
                    "\n[no console output for {quiet} s, at {:.0} s]\n{}",
                    t0.elapsed().as_secs_f64(),
                    smp.describe()
                );
            }
            if a.seconds.is_some_and(|t| t0.elapsed().as_secs() >= t) {
                eprintln!("\n[stopped after {} s]", t0.elapsed().as_secs());
                // (paused first: every processor comes out of its vCPU and leaves its state for the diagnosis)
                smp.pause();
                std::thread::sleep(Duration::from_millis(200));
                eprintln!("{}", smp.describe());
                smp.finish(End::Interrupted);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    if let Some((p, _)) = &a.vars {
        let dirty = smp.with_machine(|m| m.take_vars_dirty());
        crate::write_vars(p, dirty);
    }
    let secs = t0.elapsed().as_secs_f64();
    let n = steps.load(SeqCst);
    eprintln!("\n[end: {:?}]", smp.end());
    eprintln!(
        "[{n} instructions by the reference in {secs:.1} s: {:.1} million a second]",
        n as f64 / secs / 1e6
    );
}
