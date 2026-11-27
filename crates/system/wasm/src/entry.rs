//! The VM behind the module's `tm_*` exports: the machine kind this module is built for (`crate::platform`), on its
//! instruction set's translating engine.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use tm_devices::Signal;
use tm_devices::qcow2::Qcow2;
use tm_engine::translator::Translator;
use tm_engine_api::{Engine, PhysMem, VcpuId};
use tm_machine::{Boot, BootKind, Build, Config, Front, Host, Machine as _, Nic, Screen, State};
use tm_vmm::End;
use tm_vmm::smp::Smp;

use crate::platform::{Machine, TranslatingEngine};

use crate::code::JsSpace;
use crate::{leak, log, net, seed_volume, storage, unpack_list, unpack_named};

struct WasmHost;

impl Host for WasmHost {
    fn firmware_log(&mut self, line: &str) {
        log(&format!("firmware: {line}"));
    }
    fn clock(&self) -> std::sync::Arc<dyn Fn() -> u64 + Send + Sync> {
        crate::clock()
    }
    fn wall_ns(&mut self) -> u64 {
        crate::wall_ns()
    }
    fn console_out(&mut self, b: &[u8]) {
        crate::console_out(b)
    }
    fn console_in(&mut self, buf: &mut [u8]) -> usize {
        crate::console_in(buf)
    }
    fn random(&mut self) -> u64 {
        crate::random()
    }
}

struct Vm {
    engine: TranslatingEngine,
    mem: PhysMem,
    smp: Smp<Machine>,
    /// the state the first processor starts in (taken by its thread)
    first: Mutex<Option<State<Machine>>>,
    /// the disk images' sizes (storage 0, 1, ...), the cloud-init seed's volume (the last disk, held in memory), and
    /// the signal their devices raise when the guest has requests
    disks: Vec<u64>,
    seed: Option<Vec<u8>>,
    /// the CD/DVD drives: their images' sizes (the storages after the disks', for the drives that hold one)
    cds: Vec<Option<u64>>,
    signal: std::sync::Arc<Signal>,
    /// the machine runs the firmware, whose variable store the files thread keeps
    firmware: bool,
    /// the store of guest memory (RAM, the firmware, the frame buffer): its length, for the host to save and restore
    backing: u64,
    /// the processors' states from a saved state (`tm_restore`), taken by their threads
    restored: Mutex<Option<Vec<Option<State<Machine>>>>>,
}

/// The machine's saved state, waiting for the host to take it (`tm_saved`).
static SAVED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

static VM: OnceLock<Vm> = OnceLock::new();

fn vm() -> &'static Vm {
    VM.get().expect("tm_boot has not run")
}

/// Where the store of guest memory starts in the guest's memory (memory 1): at its start, so that a machine of 4 GiB
/// fits a 32-bit memory.
const STORE_AT: u64 = 0;

/// What the module holds of the guest's memory (RAM, the firmware's code, a frame buffer, the GPU's shared pool)
/// together: the store, in the guest's memory, which holds 16 GiB (V8's limit for a 64-bit memory).
const MAX_BACKING: u64 = (16 << 30) - STORE_AT;

/// Build the machine `id` (its SMBIOS UUID comes from it, where the machine kind has SMBIOS) with `cpus` processors, `ram_mib` MiB of guest memory (its RAM and what the machine keeps there: the
/// firmware's code, a frame buffer, the GPU's shared pool; the RAM is what they leave) and the disks whose
/// sizes are the `disks_len` numbers at `disks` (served by `tm_run_disk`), and, if `seed_len` > 0, a cloud-init seed
/// disk with the files packed at `seed` (each: its name's length and its name, its length and its bytes; lengths are
/// 32-bit little-endian), and `nics_len` network cards whose MAC addresses (6 bytes each) are at `nics` (their frames
/// go through the `tm_net_*` exports), and the user's fw_cfg files at `fw_cfg` (packed as the seed's files) and
/// SMBIOS OEM strings at `oem` (each its length and bytes). `screen`: 0 no display, 1 the standard VGA, 2 a virtio
/// GPU, 3 a virtio GPU with 3D (VirGL; the page runs the GPU worker, see `tm_gpu_link`); a machine kind without the
/// standard VGA takes 1 as a virtio GPU. With firmware (`code_len` > 0: its code and its variable store, the files thread keeps the
/// store) the first processor starts at the reset vector; without, a Linux kernel is loaded and started directly.
/// Returns 0, or -1 with the reason logged.
///
/// # Safety
/// The (pointer, length) pairs must be memory obtained from `tm_alloc` and filled by the host.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_boot(
    cpus: u32,
    ram_mib: u32,
    disks: *const u8,
    disks_len: usize,
    seed: *const u8,
    seed_len: usize,
    cds: *const u8,
    cds_len: usize,
    boot: *const u8,
    boot_len: usize,
    nics: *const u8,
    nics_len: usize,
    fw_cfg: *const u8,
    fw_cfg_len: usize,
    oem: *const u8,
    oem_len: usize,
    screen: u32,
    code: *const u8,
    code_len: usize,
    vars: *const u8,
    vars_len: usize,
    kernel: *const u8,
    kernel_len: usize,
    initrd: *const u8,
    initrd_len: usize,
    cmdline: *const u8,
    cmdline_len: usize,
    id: *const u8,
    id_len: usize,
) -> i32 {
    unsafe {
        std::panic::set_hook(Box::new(|info| log(&format!("panic: {info}"))));
        let code = std::slice::from_raw_parts(code, code_len);
        let vars = std::slice::from_raw_parts(vars, vars_len);
        let kernel = std::slice::from_raw_parts(kernel, kernel_len);
        let initrd = std::slice::from_raw_parts(initrd, initrd_len);
        let cmdline =
            String::from_utf8_lossy(std::slice::from_raw_parts(cmdline, cmdline_len)).into_owned();
        let id = String::from_utf8_lossy(std::slice::from_raw_parts(id, id_len)).into_owned();
        let ram = (ram_mib as u64) << 20;
        let cpus = cpus.clamp(1, 64) as usize;
        // (8 bytes each, little-endian; the host's buffer need not be aligned)
        let images: Vec<u64> = std::slice::from_raw_parts(disks, disks_len * 8)
            .chunks_exact(8)
            .map(|b| f64::from_le_bytes(b.try_into().unwrap()) as u64)
            .collect();
        // (a negative size: an empty drive)
        let cd_sizes: Vec<Option<u64>> = std::slice::from_raw_parts(cds, cds_len * 8)
            .chunks_exact(8)
            .map(|b| f64::from_le_bytes(b.try_into().unwrap()))
            .map(|b| (b >= 0.0).then_some(b as u64))
            .collect();
        let boot_order: Vec<BootKind> = std::slice::from_raw_parts(boot, boot_len)
            .iter()
            .filter_map(|&k| match k {
                0 => Some(BootKind::Disk),
                1 => Some(BootKind::Cdrom),
                2 => Some(BootKind::Network),
                _ => None,
            })
            .collect();
        let seed = if seed_len == 0 {
            None
        } else {
            match seed_volume(std::slice::from_raw_parts(seed, seed_len)) {
                Some(v) => Some(v),
                None => {
                    log("boot: the cloud-init settings do not fit their disk");
                    return -1;
                }
            }
        };
        // the user's fw_cfg files (packed as the seed's files) and SMBIOS OEM strings (each its length and bytes)
        let Some(fw_cfg_files) = unpack_named(std::slice::from_raw_parts(fw_cfg, fw_cfg_len))
        else {
            log("boot: the fw_cfg items are not readable");
            return -1;
        };
        let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(net::wake);
        let signal = std::sync::Arc::new(Signal::default());
        let firmware = !code.is_empty();
        let mut cfg = Config {
            cpus,
            ram,
            disks: images.clone(),
            seed: seed.as_ref().map(|v| v.len() as u64),
            cds: cd_sizes.clone(),
            boot_order,
            nics: std::slice::from_raw_parts(nics, nics_len * 6)
                .chunks_exact(6)
                .map(|m| Nic {
                    mac: m.try_into().unwrap(),
                    wake: wake.clone(),
                })
                .collect(),
            fw_cfg: fw_cfg_files
                .into_iter()
                .map(|(n, d)| (n, d.to_vec()))
                .collect(),
            oem_strings: unpack_list(std::slice::from_raw_parts(oem, oem_len))
                .into_iter()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .collect(),
            // (with a 3D screen, the guest's Vulkan too if the page offers it)
            vulkan: crate::renderer::offered(),
            screen: match screen {
                1 => Screen::Vga,
                2 => Screen::VirtioGpu,
                3 => Screen::Virgl,
                _ => Screen::None,
            },
            id,
            boot: if firmware {
                Boot::Firmware { code, vars }
            } else {
                Boot::Kernel {
                    kernel,
                    initrd,
                    cmdline: &cmdline,
                }
            },
            signal: signal.clone(),
        };
        // the RAM is what the firmware's code, a frame buffer and the GPU's shared pool leave of the size asked for
        // (in whole MiB)
        cfg.ram = 0;
        let (others, _) = Machine::memory(&cfg);
        if others + (64 << 20) > ram {
            log(&format!(
                "boot: {ram_mib} MiB of memory asked for; the firmware and the screen take {} MiB of it, too little                  is left for RAM",
                others.div_ceil(1 << 20)
            ));
            return -1;
        }
        cfg.ram = (ram - others) & !((1 << 20) - 1);
        let (backing, regions) = Machine::memory(&cfg);
        if backing > MAX_BACKING {
            log(&format!(
                "boot: {ram_mib} MiB of memory asked for; with the firmware and the screen the machine needs {} MiB, \
                 this engine holds at most {} MiB",
                backing >> 20,
                MAX_BACKING >> 20
            ));
            return -1;
        }
        let engine = TranslatingEngine::make(
            Box::new(|ram| {
                // the engine's own data in the module's memory, at low addresses, which the compiler of translated
                // code folds into its instructions (above 2 GiB it cannot)
                let arena = leak(crate::code::ARENA);
                // the store in the guest's memory, grown to hold it (the page made it with one page; new pages are
                // zero)
                let want = (STORE_AT + ram).div_ceil(1 << 16);
                let have = tm_memory::guest::tm_guest_pages();
                if want > have {
                    assert_ne!(
                        tm_memory::guest::tm_guest_grow(want - have),
                        u64::MAX,
                        "the guest's memory cannot hold {ram} bytes"
                    );
                }
                std::sync::Arc::new(JsSpace {
                    ram_at: STORE_AT,
                    arena: (arena, arena + crate::code::ARENA),
                    guest64: tm_memory::guest::tm_guest_is64() != 0,
                }) as std::sync::Arc<dyn tm_engine::host::Space>
            }),
            TranslatingEngine::HOT,
        );
        engine.set_cpus(cpus as usize);
        let mem = engine.new_ram(backing, regions);
        // The heap the VM will need while it runs is taken from the host now, in one piece, and given back to the
        // allocator: the linear memory then does not grow while the guest runs. Each growth makes V8 update every
        // instance that uses the memory, and there is one per translated unit and processor.
        {
            let have = (core::arch::wasm32::memory_size(0) as u64) << 16;
            let room = ((4u64 << 30) - have).saturating_sub(96 << 20).min(1 << 30);
            let mut v = Vec::<u8>::new();
            let _ = v.try_reserve_exact(room as usize);
        }
        let (machine, state) = match Machine::build(cfg, mem.clone(), Box::new(WasmHost)) {
            Ok((m, st, line)) => {
                log(&line);
                (m, st)
            }
            Err(e) => {
                log(&format!("boot: {e}"));
                return -1;
            }
        };
        let smp = Smp::new(machine, cpus);
        if VM
            .set(Vm {
                engine,
                mem,
                smp,
                first: Mutex::new(Some(state)),
                disks: images,
                seed,
                cds: cd_sizes,
                signal,
                firmware,
                backing,
                restored: Mutex::new(None),
            })
            .is_err()
        {
            log("tm_boot was called twice");
            return -1;
        }
        0
    }
}

type Vcpu = <TranslatingEngine as Engine>::Vcpu;

thread_local! {
    /// The vCPU of this thread's processor between two calls of `tm_run_cpu` (the page was given the thread).
    static CPU: std::cell::RefCell<Option<Vcpu>> = const { std::cell::RefCell::new(None) };
}

/// Run processor `k` on the calling thread. Returns 0 once the machine has stopped; 1 when other threads have sent
/// this thread something it is to be handed (`host_inbox`): the page takes it, then calls again.
#[unsafe(no_mangle)]
pub extern "C" fn tm_run_cpu(k: u32) -> u32 {
    let v = vm();
    let k = k as usize;
    let mut vcpu = match CPU.with(|c| c.borrow_mut().take()) {
        Some(vcpu) => vcpu,
        None => {
            // a restored machine: each processor from its saved state (none: it waits for its startup IPI as at
            // boot)
            let restored = v
                .restored
                .lock()
                .unwrap()
                .as_mut()
                .map(|cpus| cpus[k].take());
            let state = match restored {
                Some(Some(state)) => Some(state),
                _ if k == 0 => Some(
                    v.first
                        .lock()
                        .unwrap()
                        .take()
                        .expect("processor 0 runs once"),
                ),
                _ => v.smp.ap_start(k),
            };
            let Some(state) = state else {
                return 0;
            };
            v.engine.new_vcpu(VcpuId(k as u32), v.mem.clone(), state)
        }
    };
    if v.smp.run_some(k, &mut vcpu, &mut crate::code::inbox) {
        0
    } else {
        CPU.with(|c| *c.borrow_mut() = Some(vcpu));
        1
    }
}

/// Hold the machine's files on the calling thread until the machine stops, then flush them: the disk images are
/// storage 0, 1, ... (the `host_storage_*` imports), the firmware's variable store the storage after them; the
/// cloud-init seed is in memory. Returns 0; -1 if a file could not be used (the machine is then stopped, the reason
/// logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_run_disk() -> i32 {
    let v = vm();
    let fail = |what: String| {
        log(&format!("disk: {what}"));
        v.smp.finish(End::Disk { what });
        -1
    };
    let mut images = Vec::new();
    for (k, &bytes) in v.disks.iter().enumerate() {
        match Qcow2::open(storage::HostStorage(k as u32)) {
            Ok(image) if image.size() == bytes => images.push(image),
            Ok(image) => {
                return fail(format!(
                    "disk {k} holds {} bytes, the machine was built for {bytes}",
                    image.size()
                ));
            }
            Err(e) => return fail(format!("disk {k}: {e}")),
        }
    }
    let mut seed = v.seed.clone().map(tm_devices::ReadOnlyDisk);
    let mut disks: Vec<&mut dyn tm_devices::Disk> = images
        .iter_mut()
        .map(|i| i as &mut dyn tm_devices::Disk)
        .collect();
    if let Some(s) = seed.as_mut() {
        disks.push(s);
    }
    // the CD/DVD images: the storages after the disks', for the drives that hold one; the variable store after them
    let mut next = v.disks.len() as u32;
    let mut images_cd: Vec<Option<tm_devices::RawImage<storage::HostStorage>>> = v
        .cds
        .iter()
        .map(|size| {
            size.map(|_| {
                next += 1;
                tm_devices::RawImage(storage::HostStorage(next - 1))
            })
        })
        .collect();
    let cds: Vec<Option<&mut dyn tm_devices::Disk>> = images_cd
        .iter_mut()
        .map(|c| c.as_mut().map(|c| c as &mut dyn tm_devices::Disk))
        .collect();
    let mut vars = v.firmware.then_some(storage::HostStorage(next));
    let served = tm_vmm::files::serve(
        &v.smp,
        &v.mem,
        disks,
        cds,
        vars.as_mut()
            .map(|s| s as &mut dyn tm_devices::qcow2::Storage),
        &v.signal,
        |e| log(&format!("disk: {e}")),
    );
    match served {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("disk: the last flush failed: {e}"));
            -1
        }
    }
}

/// Look at the devices (timers, the console); to be called every millisecond by a thread of its own. `stop` != 0:
/// the host wants the machine to stop; `power_button` != 0: the ACPI power button was pressed; `paused` != 0: the
/// machine is to stand paused (its processors wait, its clock stands still), 0: to run; `save` != 0: the paused
/// machine's state is wanted (Suspend); `cols` x `rows`: the page's terminal (the virtio console's size, 0: none). Returns 1 once the machine has stopped, 2 when its state was taken (the
/// Translate for the processors on the calling thread (a thread of its own), for as long as the machine runs. Returns
/// at once for an engine that translates on the processors' threads.
#[unsafe(no_mangle)]
pub extern "C" fn tm_translate() {
    vm().engine.serve();
}

/// machine is frozen; `tm_saved` gives the state), 3 when it cannot be (a VirGL GPU's renderer holds the guest's 3D,
/// which the state does not have), 0 otherwise. A save that is given up (`save` back to 0) unfreezes
/// the machine.
#[unsafe(no_mangle)]
pub extern "C" fn tm_poll(
    stop: u32,
    power_button: u32,
    screen_w: u32,
    screen_h: u32,
    paused: u32,
    save: u32,
    cols: u32,
    rows: u32,
) -> u32 {
    let v = vm();
    if cols > 0 && rows > 0 {
        v.smp.with_machine(|m| {
            Front::console_size(
                m,
                cols.min(u16::MAX as u32) as u16,
                rows.min(u16::MAX as u32) as u16,
            )
        });
    }
    if stop != 0 {
        v.smp.finish(End::Interrupted);
    }
    static SAVING: AtomicU32 = AtomicU32::new(0);
    match (save != 0, SAVING.load(SeqCst)) {
        // asked while the GPU worker's renderer holds the guest's 3D: it is not in the machine's state (refused)
        (true, 0)
            if v.smp
                .with_machine(|m| Front::gpu(m).is_some_and(|g| g.renderer_in_use())) =>
        {
            return 3;
        }
        // asked, not taken yet: once every processor stopped and no disk request is held
        (true, 0) if paused != 0 && v.smp.is_paused() => {
            if let Some(state) = v.smp.try_save() {
                log(&format!(
                    "saved the machine's state ({} KiB)",
                    state.len() >> 10
                ));
                *SAVED.lock().unwrap() = state;
                SAVING.store(1, SeqCst);
                return 2;
            }
        }
        (false, 1) => {
            SAVING.store(0, SeqCst);
            SAVED.lock().unwrap().clear();
            v.smp.unfreeze();
            log("the save was given up: the machine goes on");
        }
        _ => {}
    }
    if (paused != 0) != v.smp.is_paused() {
        if paused != 0 {
            v.smp.pause();
            log("paused");
        } else {
            v.smp.resume();
            log("resumed");
        }
    }
    if power_button != 0 {
        v.smp.with_machine(|m| Front::power_button(m));
    }
    v.smp.poll();
    // the screen, for the page: what the guest shows and where; the size the page would like
    let seen = v.smp.with_machine(|m| {
        if crate::preferred_changed(screen_w, screen_h) {
            Front::prefer_screen(m, screen_w, screen_h);
        }
        Front::screen(m)
    });
    let (tablet, cursor) = v.smp.with_machine(|m| {
        let tablet = Front::tablet_in_use(m) as u32;
        // the virtio GPU's cursor: its image is the device's, at a stable address while the machine runs
        let cursor = Front::gpu(m).map_or([0; 6], |g| {
            let (c, image) = g.cursor();
            [c.shape, c.visible as u32, c.hot_x, c.hot_y, image as u32, 1]
        });
        (tablet, cursor)
    });
    crate::publish_display(
        seen.map(|s| crate::Shown {
            width: s.width,
            height: s.height,
            stride: s.stride,
            at: s.at,
            in_guest: s.in_guest,
            bpp: s.bpp,
            on_gpu: s.on_gpu,
        }),
        tablet,
        cursor,
    );
    v.smp.stopped() as u32
}

/// The words a VirGL GPU shares with the page's GPU worker's OpenGL renderer (crates/io/devices/src/virtio/gpu/link.rs),
/// or 0 if the machine has none.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_link() -> usize {
    vm().smp.with_machine(|m| {
        Front::gpu(m)
            .and_then(|g| g.link())
            .map_or(0, |p| p as usize)
    })
}

/// The machine's state, for diagnosis (each processor's last exit, the interrupt controllers, the devices: as the
/// terminal tool writes it when the console stays silent), written at `out` (up to `cap` bytes); its length.
///
/// # Safety
/// `out..out + cap` is the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_describe(out: *mut u8, cap: usize) -> usize {
    let text = vm().smp.describe();
    let n = text.len().min(cap);
    // SAFETY: the caller's buffer of `cap` bytes
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, n) };
    n
}

/// The words the GPU shares with the GPU worker's Vulkan renderer, or 0 if the machine does not offer the guest's
/// Vulkan.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_vulkan_link() -> usize {
    vm().smp.with_machine(|m| {
        Front::gpu(m)
            .and_then(|g| g.vulkan_link())
            .map_or(0, |p| p as usize)
    })
}

/// The user's pointer at (`x`, `y`) in the screen's pixels, with these buttons (bit 0 left, 1 right, 2 middle).
#[unsafe(no_mangle)]
pub extern "C" fn tm_pointer(x: i32, y: i32, buttons: u32) {
    vm().smp.with_machine(|m| Front::pointer(m, x, y, buttons));
}

/// The pointer moved by (`dx`, `dy`) screen pixels with these buttons, captured by the page: the machine's mouse, if
/// it has one (the PC's PS/2 mouse).
#[unsafe(no_mangle)]
pub extern "C" fn tm_mouse(dx: i32, dy: i32, buttons: u32) {
    vm().smp.with_machine(|m| Front::mouse(m, dx, dy, buttons));
}

/// The wheel turned `steps` (positive: toward the user).
#[unsafe(no_mangle)]
pub extern "C" fn tm_wheel(steps: i32) {
    vm().smp.with_machine(|m| Front::wheel(m, steps));
}

/// A key from the user: `len` (up to 4) scan code set 1 bytes, the first in the lowest byte of `bytes`. Returns 0
/// when the guest is not ready for it (it has not read the last key, or holds the keyboard): the caller offers it
/// again later.
#[unsafe(no_mangle)]
pub extern "C" fn tm_key(bytes: u32, len: u32) -> u32 {
    let b = bytes.to_le_bytes();
    vm().smp
        .with_machine(|m| Front::key(m, &b[..len.min(4) as usize])) as u32
}

/// How the run ended: 0 stopped by the host, 1 powered off, 2 reset, 3 shut down (triple fault), 4 halted for good,
/// 5 the engine met something it does not implement (logged), 6 the disk image could not be used (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_end() -> i32 {
    match vm().smp.end() {
        End::Interrupted => 0,
        End::PowerOff => 1,
        End::Reset => 2,
        End::Shutdown => 3,
        End::Dead { pc } => {
            log(&format!("halted for good at {pc:#x}"));
            4
        }
        End::Unsupported { pc, what } => {
            log(&format!("unsupported at {pc:#x}: {what}"));
            5
        }
        End::Disk { .. } => 6,
    }
}

/// The machine's saved state (after `tm_poll` returned 2): its address and length written to `place` (two u64).
///
/// # Safety
/// `place` points to two u64 in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_saved(place: *mut u64) {
    let saved = SAVED.lock().unwrap();
    unsafe {
        *place = saved.as_ptr() as u64;
        *place.add(1) = saved.len() as u64;
    }
}

/// Where guest memory's store is in the guest's memory (memory 1) and how long it is, written to `place` (two u64):
/// the host saves it (Suspend) and fills it before `tm_restore`.
///
/// # Safety
/// `place` points to two u64 in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_backing(place: *mut u64) {
    let v = vm();
    unsafe {
        *place = v.mem.store_at();
        *place.add(1) = v.backing;
    }
}

/// Take a saved state (`len` bytes at `ptr`) onto the machine `tm_boot` built, after the host put guest memory back
/// and before any processor runs. 0; -1 if it cannot be used (why is logged).
///
/// # Safety
/// `ptr..ptr + len` is the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_restore(ptr: *const u8, len: usize) -> i32 {
    let v = vm();
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let saved = match Machine::decode(bytes) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("restore: {e}"));
            return -1;
        }
    };
    match v.smp.restore(saved) {
        Ok(cpus) => {
            log(&format!("restored the machine's state ({} KiB)", len >> 10));
            *v.restored.lock().unwrap() = Some(cpus);
            0
        }
        Err(e) => {
            log(&format!("restore: {e}"));
            -1
        }
    }
}

/// The next frame card `k` sent (for the network glue, `crate::net`).
pub(crate) fn nic_take(k: usize) -> Option<Vec<u8>> {
    vm().smp.with_machine(|m| Front::nic_take(m, k))
}

/// Frames from the cards' networks, for the cards (by their numbers).
pub(crate) fn nics_give(frames: &[(u32, &[u8])]) {
    vm().smp.with_machine(|m| {
        for (k, f) in frames {
            Front::nic_receive(m, *k as usize, f);
        }
    });
}
