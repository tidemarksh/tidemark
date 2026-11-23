//! The VM on the terminal, for development: `tm-run --firmware OVMF_CODE.fd --vars OVMF_VARS.fd [--disk x.qcow2]...
//! [--seed dir]` or `tm-run --kernel bzImage [--initrd x] [--append "..."] [--disk x.qcow2]...`. `--seed` makes a
//! cloud-init seed disk of the files in a directory (`meta-data`, `user-data`).
//!
//! The processors are interpreted one instruction at a time by the reference (`tm_isa_x86_64::step`): slow, but
//! independent of any engine, so that the machine and the firmware can be checked on their own. The serial console
//! is the terminal (input is passed through line by line); the firmware's debug log (port 0x402) goes to stderr.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tm_devices::Signal;
use tm_devices::qcow2::Qcow2;
use tm_engine_api::{Exit, Kick, KickReason, Vcpu, VcpuId};
use tm_isa_x86_64::arch::{Activity, ArchState, rflags};
use tm_isa_x86_64::step::{Step, deliver_interrupt, step};
use tm_isa_x86_64::{Platform as Machine, WalkMem, X86_64};
use tm_memory::PhysMem;
use tm_platform_pc::{DiskSpec, Firmware, Host, Layout, Pc, boot};
use tm_vmm::End;
use tm_vmm::smp::Smp;

struct TermHost {
    start: Instant,
    input: Mutex<Receiver<u8>>,
}

impl Host for TermHost {
    fn clock(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let start = self.start;
        Arc::new(move || start.elapsed().as_nanos() as u64)
    }
    fn wall_ns(&mut self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64)
    }
    fn console_out(&mut self, b: &[u8]) {
        let mut o = std::io::stdout();
        let _ = o.write_all(b);
        let _ = o.flush();
    }
    fn console_in(&mut self, buf: &mut [u8]) -> usize {
        let rx = self.input.lock().unwrap();
        let mut n = 0;
        while n < buf.len() {
            match rx.try_recv() {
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

/// A request for a running processor's attention.
struct InterpKick {
    stop: AtomicU32,
    interrupt: AtomicBool,
}

impl Kick for InterpKick {
    fn kick(&self, reason: KickReason) {
        match reason {
            KickReason::Stop => self.stop.store(1, SeqCst),
            KickReason::Interrupt => self.interrupt.store(true, SeqCst),
        }
    }
    fn stop_word(&self) -> *const AtomicU32 {
        &self.stop
    }
}

/// A processor interpreted by the reference.
struct Interp {
    id: VcpuId,
    mem: PhysMem,
    st: ArchState,
    kick: Arc<InterpKick>,
    steps: Arc<AtomicU64>,
    /// where this processor is (linear address of the instruction), for `TM_WHERE`
    at: Arc<Vec<AtomicU64>>,
}

impl Vcpu for Interp {
    type Isa = X86_64;

    fn id(&self) -> VcpuId {
        self.id
    }
    fn run(&mut self, machine: &mut (dyn Machine + '_)) -> Exit {
        let mut fx = Vec::new();
        let mut n = 0u64;
        loop {
            if self.kick.stop.swap(0, SeqCst) != 0 {
                self.steps.fetch_add(n, SeqCst);
                return Exit::Stopped;
            }
            if self.st.activity == Activity::Shutdown {
                return Exit::Shutdown;
            }
            // (interrupts are looked for when a kick says so, and every 64 instructions: the processor's own timer
            // and the 8259s raise them without a kick)
            let look = self.kick.interrupt.swap(false, SeqCst)
                || n.is_multiple_of(64)
                || self.st.activity == Activity::Halted;
            if look
                && self.st.rflags & rflags::IF != 0
                && !self.st.interrupt_shadow
                && let Some(v) = machine.pending_interrupt()
            {
                machine.acknowledge_interrupt(v);
                let mut wm = WalkMem {
                    mem: &self.mem,
                    platform: machine,
                };
                match deliver_interrupt(&mut self.st, &mut wm, v, &mut fx) {
                    Step::Shutdown => return Exit::Shutdown,
                    Step::Unsupported(what) => {
                        return Exit::Unsupported {
                            rip: self.st.rip,
                            what,
                        };
                    }
                    _ => {}
                }
            }
            if self.st.activity == Activity::Halted || self.st.activity == Activity::WaitForSipi {
                self.steps.fetch_add(n, SeqCst);
                return Exit::Halted;
            }
            let mut wm = WalkMem {
                mem: &self.mem,
                platform: machine,
            };
            let r = step(&mut self.st, &mut wm, &mut fx);
            fx.clear();
            n += 1;
            if n.is_multiple_of(65536) {
                let cs = &self.st.seg[tm_isa_x86_64::arch::seg::CS];
                self.at[self.id.0 as usize].store(cs.base.wrapping_add(self.st.rip), SeqCst);
            }
            match r {
                Step::Done | Step::Halted => {}
                Step::Shutdown => return Exit::Shutdown,
                Step::Unsupported(what) => {
                    return Exit::Unsupported {
                        rip: self.st.rip,
                        what,
                    };
                }
            }
        }
    }
    fn state(&mut self) -> ArchState {
        self.st.clone()
    }
    fn set_state(&mut self, state: &ArchState) {
        self.st = state.clone();
    }
    fn kicker(&self) -> Arc<dyn Kick> {
        self.kick.clone()
    }
}

fn vcpu(
    k: usize,
    mem: &PhysMem,
    st: ArchState,
    steps: &Arc<AtomicU64>,
    at: &Arc<Vec<AtomicU64>>,
) -> Interp {
    Interp {
        at: at.clone(),
        id: VcpuId(k as u32),
        mem: mem.clone(),
        st,
        kick: Arc::new(InterpKick {
            stop: AtomicU32::new(0),
            interrupt: AtomicBool::new(false),
        }),
        steps: steps.clone(),
    }
}

struct Args {
    firmware: Option<String>,
    vars: Option<String>,
    kernel: Option<String>,
    initrd: Option<String>,
    append: String,
    disks: Vec<String>,
    cds: Vec<String>,
    screen: bool,
    /// the screen through a virtio GPU instead of the standard VGA
    gpu: bool,
    seed: Option<String>,
    mem_mib: u64,
    cpus: usize,
    seconds: u64,
}

fn args() -> Args {
    let mut a = Args {
        firmware: None,
        vars: None,
        kernel: None,
        initrd: None,
        append: "console=ttyS0".into(),
        disks: Vec::new(),
        cds: Vec::new(),
        screen: false,
        gpu: false,
        seed: None,
        mem_mib: 1024,
        cpus: 1,
        seconds: 0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--firmware" => a.firmware = Some(v()),
            "--vars" => a.vars = Some(v()),
            "--kernel" => a.kernel = Some(v()),
            "--initrd" => a.initrd = Some(v()),
            "--append" => a.append = v(),
            "--disk" => a.disks.push(v()),
            "--cd" => a.cds.push(v()),
            "--screen" => a.screen = true,
            "--gpu" => a.gpu = true,
            "--seed" => a.seed = Some(v()),
            "--mem" => a.mem_mib = v().parse().expect("--mem MiB"),
            "--cpus" => a.cpus = v().parse().expect("--cpus N"),
            "--seconds" => a.seconds = v().parse().expect("--seconds N"),
            other => panic!("unknown argument {other}"),
        }
    }
    a
}

fn main() {
    let a = args();
    let read = |p: &str| std::fs::read(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let code = a.firmware.as_deref().map(read).unwrap_or_default();
    let vars = a.vars.as_deref().map(read).unwrap_or_default();
    let layout = Layout::new(a.mem_mib << 20, code.len() as u64, vars.len() as u64)
        .with_vram(if a.screen && !a.gpu { 16 << 20 } else { 0 });
    let mem = PhysMem::alloc(layout.backing(), layout.regions(), None);
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        while std::io::stdin().read(&mut b).is_ok_and(|n| n == 1) {
            if tx.send(if b[0] == b'\n' { b'\r' } else { b[0] }).is_err() {
                break;
            }
        }
    });
    let host = Box::new(TermHost {
        start: Instant::now(),
        input: Mutex::new(rx),
    });
    let signal = Arc::new(Signal::default());
    let mut images: Vec<Qcow2<std::fs::File>> = a
        .disks
        .iter()
        .map(|p| {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(p)
                .unwrap_or_else(|e| panic!("{p}: {e}"));
            Qcow2::open(f).unwrap_or_else(|e| panic!("{p}: {e}"))
        })
        .collect();
    let seed = a.seed.as_ref().map(|dir| {
        let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("{dir}: {e}"))
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        let list: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        tm_devices::ReadOnlyDisk(
            tm_devices::fat::volume("cidata", &list).expect("the seed files fit"),
        )
    });
    let mut specs: Vec<DiskSpec> = images
        .iter()
        .map(|q| DiskSpec {
            bytes: q.size(),
            read_only: false,
            seed: false,
        })
        .collect();
    if let Some(s) = &seed {
        specs.push(DiskSpec {
            bytes: s.0.len() as u64,
            read_only: true,
            seed: true,
        });
    }
    let mut cd_images: Vec<tm_devices::RawImage<std::fs::File>> = a
        .cds
        .iter()
        .map(|p| {
            tm_devices::RawImage(std::fs::File::open(p).unwrap_or_else(|e| panic!("{p}: {e}")))
        })
        .collect();
    let cd_sizes: Vec<Option<u64>> = a
        .cds
        .iter()
        .map(|p| {
            Some(
                std::fs::metadata(p)
                    .unwrap_or_else(|e| panic!("{p}: {e}"))
                    .len(),
            )
        })
        .collect();
    let firmware = (!code.is_empty()).then(|| {
        mem.write(layout.code_base(), &code)
            .expect("place the firmware");
        Firmware {
            vars,
            boot_order: vec![
                tm_platform_pc::BootKind::Disk,
                tm_platform_pc::BootKind::Cdrom,
                tm_platform_pc::BootKind::Network,
            ],
        }
    });
    let direct = firmware.is_none();
    // (a fixed UUID: the terminal's machine is always the same one)
    let uuid = tm_platform_pc::smbios::uuid_of("tm-run");
    let pc = Pc::new(
        host,
        mem.clone(),
        layout,
        a.cpus,
        uuid,
        &specs,
        &cd_sizes,
        signal.clone(),
        &[],
        tm_platform_pc::GuestData::default(),
        firmware,
        if a.gpu {
            Some(tm_platform_pc::ScreenDevice::VirtioGpu)
        } else {
            a.screen.then_some(tm_platform_pc::ScreenDevice::Vga)
        },
    );
    let first = if direct {
        let kernel = read(a.kernel.as_deref().expect("--firmware or --kernel"));
        let initrd = a.initrd.as_deref().map(read).unwrap_or_default();
        let (st, _) = boot::load_linux(
            &mem,
            &layout,
            &pc.acpi_machine(),
            &pc.smbios(),
            &kernel,
            &initrd,
            &a.append,
        )
        .unwrap_or_else(|e| panic!("boot: {e}"));
        st
    } else {
        ArchState::default()
    };
    let smp = Arc::new(Smp::new(pc, a.cpus));
    let steps = Arc::new(AtomicU64::new(0));
    let at: Arc<Vec<AtomicU64>> = Arc::new((0..a.cpus).map(|_| AtomicU64::new(0)).collect());
    let t0 = Instant::now();
    std::thread::scope(|s| {
        for k in 1..a.cpus {
            let (smp, mem, steps, at) = (smp.clone(), mem.clone(), steps.clone(), at.clone());
            s.spawn(move || smp.run_ap(k, |st| vcpu(k, &mem, st, &steps, &at)));
        }
        {
            let (smp, at) = (smp.clone(), at.clone());
            let show = std::env::var_os("TM_WHERE").is_some();
            s.spawn(move || {
                let mut shown = Instant::now();
                while !smp.stopped() {
                    smp.poll();
                    std::thread::sleep(Duration::from_millis(1));
                    if show && shown.elapsed() >= Duration::from_secs(5) {
                        shown = Instant::now();
                        let w: Vec<String> = at
                            .iter()
                            .map(|a| format!("{:#x}", a.load(SeqCst)))
                            .collect();
                        eprintln!(
                            "[where] {:.0} s: {}",
                            t0.elapsed().as_secs_f64(),
                            w.join(" ")
                        );
                    }
                    if a.seconds > 0 && t0.elapsed().as_secs() >= a.seconds {
                        smp.finish(End::Interrupted);
                    }
                }
            });
        }
        if !specs.is_empty() || !cd_images.is_empty() {
            let (smp, mem, signal) = (smp.clone(), mem.clone(), signal.clone());
            let mut seed = seed;
            let images = &mut images;
            let cd_images = &mut cd_images;
            s.spawn(move || {
                let mut disks: Vec<&mut dyn tm_devices::Disk> = images
                    .iter_mut()
                    .map(|q| q as &mut dyn tm_devices::Disk)
                    .collect();
                if let Some(s) = seed.as_mut() {
                    disks.push(s);
                }
                let cds: Vec<Option<&mut dyn tm_devices::Disk>> = cd_images
                    .iter_mut()
                    .map(|c| Some(c as &mut dyn tm_devices::Disk))
                    .collect();
                let r = tm_vmm::disk::serve(&*smp, &mem, disks, cds, None, &signal, |e| {
                    eprintln!("[disk] {e}")
                });
                if let Err(e) = r {
                    eprintln!("[disk] the last flush failed: {e}");
                }
            });
        }
        let mut v = vcpu(0, &mem, first, &steps, &at);
        smp.run(0, &mut v);
        let st = v.state();
        eprintln!(
            "\n[tm-run] {:?} after {:.1} s, {} instructions; processor 0 at {:#x} (CS {:#x}), unknown ports {:x?}",
            smp.end(),
            t0.elapsed().as_secs_f64(),
            steps.load(SeqCst),
            st.rip,
            st.seg[tm_isa_x86_64::arch::seg::CS].selector,
            smp.pc().unknown_ports
        );
    });
    if let Some(p) = &a.vars
        && let Some(f) = &mut smp.pc().flash
    {
        let dirty = f.take_dirty();
        if !dirty.is_empty() {
            let mut v = std::fs::read(p).unwrap();
            for (at, bytes) in dirty {
                v[at..at + bytes.len()].copy_from_slice(&bytes);
            }
            std::fs::write(p, v).unwrap();
        }
    }
}
