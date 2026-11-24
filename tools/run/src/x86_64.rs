//! The x86-64 PC (q35) on the terminal (its serial port is the 16550 at 0x3f8).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tm_devices::{Disk, Signal};
use tm_engine_api::{Engine, Exit, Kick, KickReason, Region, Vcpu, VcpuId};
use tm_isa_x86_64::arch::{Activity, ArchState, rflags};
use tm_isa_x86_64::engine::{FnEngine, HOT};
use tm_isa_x86_64::step::{Step, deliver_interrupt, step};
use tm_isa_x86_64::{Platform as Machine, WalkMem, X86_64};
use tm_memory::PhysMem;
use tm_platform_pc::{BootKind, DiskSpec, Firmware, Host, Layout, NicSpec, Pc, ScreenDevice, boot};
use tm_vmm::End;
use tm_vmm::smp::Smp;

use crate::{Args, EngineKind, Network, Screen};

struct TermHost {
    start: Instant,
    input: Mutex<Receiver<u8>>,
    /// when the console last wrote
    heard: Arc<std::sync::atomic::AtomicU64>,
    /// Ctrl-\ came: the next key is a Magic SysRq request (`sysrq` holds it, plus 0x100, for the device loop)
    break_next: bool,
    sysrq: Arc<AtomicU32>,
}

impl Host for TermHost {
    fn clock(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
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

/// The interpreting engine: the reference runs every instruction. (It is to join the arm64 one in `tm_engine`.)
struct InterpEngine {
    /// where each processor is (linear address of the instruction), for `TM_WHERE`
    at: Arc<[AtomicU64; 64]>,
}

impl Default for InterpEngine {
    fn default() -> InterpEngine {
        InterpEngine {
            at: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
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

struct Interp {
    id: VcpuId,
    mem: PhysMem,
    st: ArchState,
    kick: Arc<InterpKick>,
    steps: u64,
    at: Arc<[AtomicU64; 64]>,
}

impl Engine for InterpEngine {
    type Isa = X86_64;
    type Vcpu = Interp;
    fn name(&self) -> &'static str {
        "interp"
    }
    fn new_ram(&self, bytes: u64, regions: Vec<Region>) -> PhysMem {
        PhysMem::alloc(bytes, regions, None)
    }
    fn new_vcpu(&self, id: VcpuId, mem: PhysMem, st: ArchState) -> Interp {
        Interp {
            id,
            mem,
            st,
            kick: Arc::new(InterpKick {
                stop: AtomicU32::new(0),
                interrupt: AtomicBool::new(false),
            }),
            steps: 0,
            at: self.at.clone(),
        }
    }
}

impl Vcpu for Interp {
    type Isa = X86_64;

    fn id(&self) -> VcpuId {
        self.id
    }
    fn run(&mut self, machine: &mut (dyn Machine + '_)) -> Exit {
        let mut fx = Vec::new();
        loop {
            if self.kick.stop.swap(0, SeqCst) != 0 {
                return Exit::Stopped;
            }
            if self.st.activity == Activity::Shutdown {
                return Exit::Shutdown;
            }
            // (interrupts are looked for when a kick says so, and every 64 instructions: the processor's own timer
            // and the 8259s raise them without a kick)
            let look = self.kick.interrupt.swap(false, SeqCst)
                || self.steps.is_multiple_of(64)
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
                return Exit::Halted;
            }
            let mut wm = WalkMem {
                mem: &self.mem,
                platform: machine,
            };
            let r = step(&mut self.st, &mut wm, &mut fx);
            fx.clear();
            self.steps += 1;
            if self.steps.is_multiple_of(65536)
                && let Some(a) = self.at.get(self.id.0 as usize)
            {
                let cs = &self.st.seg[tm_isa_x86_64::arch::seg::CS];
                a.store(cs.base.wrapping_add(self.st.rip), SeqCst);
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

/// The runtime functions x86's translated code imports, in the order its emitter declares them
/// (`tm_engine::host::RT_IMPORTS`).
fn imports() -> tm_wasm_host::Imports {
    use tm_isa_x86_64::engine::rt::*;
    use tm_wasm_host::wasmtime::Func;
    Arc::new(|store| {
        vec![
            Func::wrap(&mut *store, |a: i64, s: i32| {
                rt_load(a as u64, s as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64, s: i32, v: i64| {
                rt_store(a as u64, s as u32, v as u64)
            })
            .into(),
            Func::wrap(&mut *store, |a: i64| rt_load128(a as u64)).into(),
            Func::wrap(&mut *store, |a: i64| rt_store128(a as u64)).into(),
            Func::wrap(
                &mut *store,
                |k: i32, s: i32, a: i64, b: i64, r: i64, x: i64| {
                    rt_flags(k as u32, s as u32, a as u64, b as u64, r as u64, x as u64) as i64
                },
            )
            .into(),
            Func::wrap(&mut *store, |h: i32, hi: i64, lo: i64, d: i64, s: i32| {
                rt_div(h as u32, hi as u64, lo as u64, d as u64, s as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64, b: i64, s: i32| {
                rt_mulhi(a as u64, b as u64, s as u32) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64| rt_slot(a as u64)).into(),
            Func::wrap(&mut *store, |i: i32| rt_vop(i as u32)).into(),
            Func::wrap(&mut *store, |i: i32, a: i64, b: i64| {
                rt_fop(i as u32, a as u64, b as u64) as i64
            })
            .into(),
            Func::wrap(&mut *store, |a: i64, s: i32, o: i64, n: i64| {
                rt_cas(a as u64, s as u32, o as u64, n as u64) as i32
            })
            .into(),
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
            go(engine, a, None)
        }
        EngineKind::Interp => {
            let engine = InterpEngine::default();
            let at = engine.at.clone();
            go(engine, a, Some(at))
        }
    }
}

fn go<E: Engine<Isa = X86_64> + Sync>(engine: E, a: Args, at: Option<Arc<[AtomicU64; 64]>>) {
    let code = a.firmware.clone().unwrap_or_default();
    let vars = a.vars.as_ref().map(|v| v.1.clone()).unwrap_or_default();
    let layout = Layout::new(a.mem_mib << 20, code.len() as u64, vars.len() as u64).with_vram(
        if a.screen == Some(Screen::Vga) {
            16 << 20
        } else {
            0
        },
    );
    let mem = engine.new_ram(layout.backing(), layout.regions());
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
    let mut specs: Vec<DiskSpec> = Vec::new();
    for p in &a.disks {
        let (d, bytes) = crate::open_disk(p);
        disks.push(d);
        specs.push(DiskSpec {
            bytes,
            read_only: false,
            seed: false,
        });
    }
    if let Some(dir) = &a.seed {
        let volume = crate::seed_volume(dir);
        specs.push(DiskSpec {
            bytes: volume.len() as u64,
            read_only: true,
            seed: true,
        });
        disks.push(Box::new(tm_devices::ReadOnlyDisk(volume)));
    }
    let mut cds: Vec<Box<dyn Disk + Send>> = Vec::new();
    let mut cd_sizes: Vec<Option<u64>> = Vec::new();
    for p in &a.cds {
        let (d, bytes) = crate::open_cd(p);
        cds.push(d);
        cd_sizes.push(Some(bytes));
    }
    let nics: Vec<NicSpec> = if a.nic {
        vec![NicSpec {
            mac: crate::MAC,
            wake: Arc::new(|| {}),
        }]
    } else {
        Vec::new()
    };
    let firmware = (!code.is_empty()).then(|| {
        mem.write(layout.code_base(), &code)
            .expect("place the firmware");
        Firmware {
            vars,
            boot_order: vec![BootKind::Cdrom, BootKind::Disk, BootKind::Network],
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
        &nics,
        tm_platform_pc::GuestData::default(),
        firmware,
        a.screen.map(|s| match s {
            Screen::Vga => ScreenDevice::Vga,
            Screen::Virtio => ScreenDevice::VirtioGpu,
        }),
    );
    let first = if direct {
        let append = a.append.clone().unwrap_or_else(|| "console=ttyS0".into());
        let (st, _) = boot::load_linux(
            &mem,
            &layout,
            &pc.acpi_machine(),
            &pc.smbios(),
            a.kernel.as_ref().unwrap(),
            a.initrd.as_deref().unwrap_or_default(),
            &append,
        )
        .unwrap_or_else(|e| panic!("boot: {e}"));
        st
    } else {
        ArchState::default()
    };
    let cpus = a.cpus;
    let smp = Arc::new(Smp::new(pc, cpus));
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
                    v.state().rip
                } else {
                    smp.run_ap(k, |st| engine.new_vcpu(VcpuId(k as u32), mem.clone(), st));
                    0
                };
                if k == 0 {
                    steps.store(n, SeqCst);
                }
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
                let r = tm_vmm::disk::serve(&**smp, &mem, list, cds, None, &signal, |e| {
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
                smp.with_machine(|pc| {
                    let mut out = Vec::new();
                    net.exchange(
                        || pc.nics.get_mut(0).and_then(|n| n.take()),
                        |f| out.push(f.to_vec()),
                    );
                    for f in out {
                        pc.nic_receive(0, &f);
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
                smp.with_machine(|pc| pc.power_button());
            }
            let k = sysrq.swap(0, SeqCst);
            if k != 0 {
                eprintln!("\n[Magic SysRq {:?} on the serial line]", (k as u8) as char);
                smp.with_machine(|pc| pc.serial_sysrq(k as u8));
            }
            if let Some(quiet) = silence.due() {
                eprintln!(
                    "\n[no console output for {quiet} s, at {:.0} s]\n{}",
                    t0.elapsed().as_secs_f64(),
                    smp.describe()
                );
            }
            if a.seconds.is_some_and(|t| t0.elapsed().as_secs() >= t) {
                eprintln!(
                    "\n[stopped after {} s]\n{}",
                    t0.elapsed().as_secs(),
                    smp.describe()
                );
                smp.finish(End::Interrupted);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    if let Some((p, _)) = &a.vars {
        let dirty = smp
            .pc()
            .flash
            .as_mut()
            .map(|f| f.take_dirty())
            .unwrap_or_default();
        crate::write_vars(p, dirty);
    }
    eprintln!(
        "\n[end: {:?}]\n[after {:.1} s; processor 0 at {:#x}; unknown ports {:x?}]",
        smp.end(),
        t0.elapsed().as_secs_f64(),
        steps.load(SeqCst),
        smp.pc().unknown_ports
    );
}
