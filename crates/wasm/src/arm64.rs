//! The arm64 VM (`tidemark-arm64.wasm`): the arm64 virt machine on the arm64 engine, behind the same `tm_*` exports
//! as the x86 one. Its console is the PL011 (the guest's `ttyAMA0`); its disks, network cards, screen (a virtio GPU,
//! with VirGL or not), tablet and keyboard are virtio devices on the PCI Express host, interrupting through INTx.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};

use tm_devices::Signal;
use tm_devices::qcow2::Qcow2;
use tm_devices::virtio::scsi::VirtioScsi;
use tm_devices::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioInput, VirtioNet};
use tm_engine_api::{Engine, PhysMem, VcpuId};
use tm_isa_arm64::ArchState;
use tm_isa_arm64::engine::FnEngine;
use tm_platform_arm64_virt::Virt;
use tm_platform_arm64_virt::pci::{BootKind, Function, NoMsi};
use tm_vmm::End;
use tm_vmm::smp::Smp;

use crate::code::{ARENA, JsSpace};
use crate::{leak, log, net, seed_volume, storage, unpack_named};

struct Vm {
    engine: FnEngine,
    mem: PhysMem,
    smp: Smp<Virt>,
    /// the state the first processor starts in (taken by its thread)
    first: Mutex<Option<ArchState>>,
    /// the disk images' sizes (storage 0, 1, ...) and the cloud-init seed's volume (the last disk, in memory)
    disks: Vec<u64>,
    seed: Option<Vec<u8>>,
    /// the CD/DVD drives' images' sizes (none: an empty drive)
    cds: Vec<Option<u64>>,
    signal: Arc<Signal>,
    /// the machine runs the firmware, whose variable store the files thread keeps
    firmware: bool,
    backing: u64,
    /// the processors' states from a saved state (`tm_restore`), taken by their threads
    restored: Mutex<Option<Vec<Option<ArchState>>>>,
}

/// The machine's saved state, waiting for the host to take it (`tm_saved`).
static SAVED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

static VM: OnceLock<Vm> = OnceLock::new();

fn vm() -> &'static Vm {
    VM.get().expect("tm_boot has not run")
}

/// The most the store of RAM and the firmware's code holds: one allocation in the 32-bit linear memory, which is
/// smaller than 2 GiB (as the x86 module's).
const MAX_BACKING: u64 = (2 << 30) - 1;

/// Build the machine; the arguments are the x86 module's (see `x86::tm_boot`). The arm64 machine's CD/DVD drives
/// are virtio SCSI hosts (one drive each); it has no SMBIOS and no standard VGA: `screen` 1 is taken as 2 (a virtio
/// GPU). With
/// firmware (`code_len` > 0) the first processor starts at address 0, in ArmVirtQemu; without, a Linux Image is
/// started directly.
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
    _oem: *const u8,
    _oem_len: usize,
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
    _id: *const u8,
    _id_len: usize,
) -> i32 {
    unsafe {
        std::panic::set_hook(Box::new(|info| log(&format!("panic: {info}"))));
        let code = std::slice::from_raw_parts(code, code_len);
        let vars = std::slice::from_raw_parts(vars, vars_len);
        let kernel = std::slice::from_raw_parts(kernel, kernel_len);
        let initrd = std::slice::from_raw_parts(initrd, initrd_len);
        let cmdline =
            String::from_utf8_lossy(std::slice::from_raw_parts(cmdline, cmdline_len)).into_owned();
        let ram = (ram_mib as u64) << 20;
        let cpus = cpus.clamp(1, 64) as usize;
        if ram + code.len() as u64 > MAX_BACKING {
            log(&format!(
                "boot: {ram_mib} MiB of memory asked for; with the firmware's {} KiB, this engine holds at most {} MiB",
                code.len() >> 10,
                (MAX_BACKING - code.len() as u64) >> 20
            ));
            return -1;
        }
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
        let images: Vec<u64> = std::slice::from_raw_parts(disks, disks_len * 8)
            .chunks_exact(8)
            .map(|b| f64::from_le_bytes(b.try_into().unwrap()) as u64)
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
        let Some(fw_cfg_files) = unpack_named(std::slice::from_raw_parts(fw_cfg, fw_cfg_len))
        else {
            log("boot: the fw_cfg items are not readable");
            return -1;
        };
        let engine = FnEngine::new(
            Box::new(|ram| {
                // the engine's own data first: low addresses, which the compiler of translated code folds into its
                // instructions (above 2 GiB it cannot)
                let arena = leak(ARENA);
                let at = leak(ram);
                Arc::new(JsSpace {
                    ram_at: at,
                    arena: (arena, arena + ARENA),
                }) as Arc<dyn tm_engine::host::Space>
            }),
            tm_isa_arm64::engine::HOT,
        );
        let mem = engine.new_ram(
            ram + code.len() as u64,
            Virt::regions(ram, code.len() as u64),
        );
        // (as the x86 module: the heap the VM will need is taken now, so that the linear memory does not grow while
        // the guest runs; each growth updates every instance of every unit)
        {
            let have = (core::arch::wasm32::memory_size(0) as u64) << 16;
            let room = ((4u64 << 30) - have).saturating_sub(96 << 20).min(1 << 30);
            let mut v = Vec::<u8>::new();
            let _ = v.try_reserve_exact(room as usize);
        }
        let epoch = crate::wall_ns() / 1_000_000_000;
        let mut virt = Virt::new(mem.clone(), ram, cpus, crate::clock(), epoch);
        for (name, data) in fw_cfg_files {
            virt.fw_cfg
                .file(&name, tm_devices::fw_cfg::Content::Bytes(data.to_vec()));
        }
        // the disks, the seed (read only), then the network cards
        let signal = Arc::new(Signal::default());
        for &bytes in &images {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Blk(VirtioBlk::new(
                bytes,
                signal.clone(),
                bar,
                false,
            )));
        }
        if let Some(v) = &seed {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Blk(VirtioBlk::new(
                v.len() as u64,
                signal.clone(),
                bar,
                true,
            )));
        }
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(net::wake);
        for m in std::slice::from_raw_parts(nics, nics_len * 6).chunks_exact(6) {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Net(VirtioNet::new(
                m.try_into().unwrap(),
                bar,
                wake.clone(),
            )));
        }
        // the screen: a virtio GPU (3: with VirGL), the tablet and the keyboard
        if screen != 0 {
            let bar = virt.pci.next_bar();
            virt.pci
                .add(Function::Gpu(VirtioGpu::new(bar, 1280, 800, screen == 3)));
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Input(VirtioInput::new(bar)));
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Input(VirtioInput::keyboard(bar)));
        }
        // the CD/DVD drives, each a virtio SCSI host
        for &size in &cd_sizes {
            let bar = virt.pci.next_bar();
            virt.pci
                .add(Function::Scsi(VirtioScsi::new(size, signal.clone(), bar)));
        }
        // what the firmware boots from, in order
        if !boot_order.is_empty() {
            let order = tm_platform_arm64_virt::pci::boot_order(
                &boot_order,
                &virt.pci.functions,
                images.len(),
            );
            virt.fw_cfg
                .file("bootorder", tm_devices::fw_cfg::Content::Bytes(order));
        }
        // the console with a size (the guest's hvc0): the terminal's keys go to it once the guest's driver is ready
        let bar = virt.pci.next_bar();
        virt.pci
            .add(Function::Console(VirtioConsole::new(bar, 80, 24)));
        let firmware = !code.is_empty();
        let state = if firmware {
            if mem
                .write(tm_platform_arm64_virt::map::FLASH0, code)
                .is_err()
            {
                log("boot: the firmware does not fit");
                return -1;
            }
            match virt.boot_firmware(vars.to_vec()) {
                Ok(st) => st,
                Err(e) => {
                    log(&format!("boot: {e}"));
                    return -1;
                }
            }
        } else {
            let initrd = (!initrd.is_empty()).then_some(initrd);
            match virt.boot_linux(kernel, initrd, &cmdline) {
                Ok(st) => st,
                Err(e) => {
                    log(&format!("boot: {e}"));
                    return -1;
                }
            }
        };
        log(&format!(
            "arm64: {cpus} processors, {ram_mib} MiB, {}",
            if firmware {
                format!("UEFI firmware of {} KiB", code.len() >> 10)
            } else {
                format!("kernel of {} KiB started directly", kernel.len() >> 10)
            }
        ));
        let smp = Smp::new(virt, cpus);
        let built = Vm {
            engine,
            backing: ram + code.len() as u64,
            mem,
            smp,
            first: Mutex::new(Some(state)),
            disks: images,
            seed,
            cds: cd_sizes,
            signal,
            firmware,
            restored: Mutex::new(None),
        };
        if VM.set(built).is_err() {
            log("tm_boot was called twice");
            return -1;
        }
        0
    }
}

/// Run processor `k` on the calling thread, until the machine stops.
#[unsafe(no_mangle)]
pub extern "C" fn tm_run_cpu(k: u32) {
    let v = vm();
    let k = k as usize;
    // a restored machine: each processor from its saved state (none: it is off until CPU_ON, as at boot)
    let restored = v.restored.lock().unwrap().as_mut().map(|r| r[k].take());
    if let Some(Some(state)) = restored {
        let mut vcpu = v.engine.new_vcpu(VcpuId(k as u32), v.mem.clone(), state);
        v.smp.run(k, &mut vcpu);
        return;
    }
    if k == 0 {
        let state = v
            .first
            .lock()
            .unwrap()
            .take()
            .expect("processor 0 runs once");
        let mut vcpu = v.engine.new_vcpu(VcpuId(0), v.mem.clone(), state);
        v.smp.run(0, &mut vcpu);
    } else {
        v.smp.run_ap(k, |state| {
            v.engine.new_vcpu(VcpuId(k as u32), v.mem.clone(), state)
        });
    }
}

/// Hold the machine's files on the calling thread until the machine stops (as the x86 module's): the disk images
/// are storage 0, 1, ..., the firmware's variable store the storage after them; the seed is in memory.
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

/// Look at the devices (timers, the serial port, the screen); every millisecond, by a thread of its own. The
/// arguments and the result are the x86 module's (see `x86::tm_poll`): 2 when the machine's state was taken (Suspend:
/// the machine is frozen, `tm_saved` gives the state), 3 when it cannot be (a VirGL GPU's renderer holds the
/// guest's 3D).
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
    if stop != 0 {
        v.smp.finish(End::Interrupted);
    }
    static SAVING: AtomicU32 = AtomicU32::new(0);
    match (save != 0, SAVING.load(SeqCst)) {
        // asked while the GPU worker's renderer holds the guest's 3D: it is not in the machine's state (refused)
        (true, 0)
            if v.smp
                .with_machine(|m| m.gpu().is_some_and(|g| g.renderer_in_use())) =>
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
    // (frozen: nothing goes in or out until the save is given up)
    if SAVING.load(SeqCst) != 0 {
        return v.smp.stopped() as u32;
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
        v.smp.with_machine(|m| m.power_button());
    }
    v.smp.poll();
    // the serial port: the terminal's keys in, what the guest wrote out
    let mut buf = [0u8; 256];
    let n = crate::console_in(&mut buf);
    let (out, seen, tablet, cursor) = v.smp.with_machine(|m| {
        if n > 0 {
            m.console_input(&buf[..n]);
        }
        if cols > 0 && rows > 0 {
            m.console_size(
                cols.min(u16::MAX as u32) as u16,
                rows.min(u16::MAX as u32) as u16,
            );
        }
        if crate::preferred_changed(screen_w, screen_h) {
            m.prefer_screen(screen_w, screen_h);
        }
        // the virtio GPU's cursor: its image is the device's, at a stable address while the machine runs
        let cursor = m.gpu().map_or([0; 6], |g| {
            let (c, image) = g.cursor();
            [c.shape, c.visible as u32, c.hot_x, c.hot_y, image as u32, 1]
        });
        (
            m.console_output(),
            m.screen(),
            m.tablet_in_use() as u32,
            cursor,
        )
    });
    if !out.is_empty() {
        crate::console_out(&out);
    }
    crate::publish_display(
        seen.map(|(width, height, stride, at, on_gpu)| crate::Shown {
            width,
            height,
            stride,
            at: at as u32,
            bpp: 32,
            on_gpu,
        }),
        tablet,
        cursor,
    );
    v.smp.stopped() as u32
}

/// The words a VirGL GPU shares with the page's GPU worker, or 0 if the machine has none.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_link() -> u32 {
    vm().smp
        .with_machine(|m| m.gpu().and_then(|g| g.link()).map_or(0, |p| p as u32))
}

/// The user's pointer at (`x`, `y`) in the screen's pixels, with these buttons: the tablet.
#[unsafe(no_mangle)]
pub extern "C" fn tm_pointer(x: i32, y: i32, buttons: u32) {
    vm().smp.with_machine(|m| {
        if !m.frozen {
            m.pointer(x, y, buttons)
        }
    });
}

/// The arm64 machine has no relative mouse: the tablet takes the pointer (the page sends no motion while it is used).
#[unsafe(no_mangle)]
pub extern "C" fn tm_mouse(_dx: i32, _dy: i32, _buttons: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn tm_wheel(steps: i32) {
    vm().smp.with_machine(|m| {
        if !m.frozen {
            m.wheel(steps)
        }
    });
}

/// A key from the user (scan code set 1 bytes, the first in the lowest byte): the virtio keyboard. Taken (a key the
/// guest's driver is not there for is dropped), but while the machine is frozen (0: offer it again later).
#[unsafe(no_mangle)]
pub extern "C" fn tm_key(bytes: u32, len: u32) -> u32 {
    let b = bytes.to_le_bytes();
    vm().smp.with_machine(|m| {
        if m.frozen {
            return 0;
        }
        m.key(&b[..len.min(4) as usize]);
        1
    })
}

/// How the run ended (as the x86 module's).
#[unsafe(no_mangle)]
pub extern "C" fn tm_end() -> i32 {
    match vm().smp.end() {
        End::Interrupted => 0,
        End::PowerOff => 1,
        End::Reset => 2,
        End::Shutdown => 3,
        End::Dead { rip } => {
            log(&format!("halted for good at {rip:#x}"));
            4
        }
        End::Unsupported { rip, what } => {
            log(&format!("unsupported at {rip:#x}: {what}"));
            5
        }
        End::Disk { .. } => 6,
    }
}

/// The machine's saved state (after `tm_poll` returned 2): its address and length written to `place` (two u32).
///
/// # Safety
/// `place` points to two u32 in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_saved(place: *mut u32) {
    let saved = SAVED.lock().unwrap();
    unsafe {
        *place = saved.as_ptr() as u32;
        *place.add(1) = saved.len() as u32;
    }
}

/// # Safety
/// `place` points to two u32 in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_backing(place: *mut u32) {
    let v = vm();
    unsafe {
        *place = v.mem.host_ptr() as u32;
        *place.add(1) = v.backing as u32;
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
    let saved = match tm_platform_arm64_virt::state::SavedState::decode(bytes) {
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
    vm().smp.with_machine(|m| {
        m.pci
            .functions
            .iter_mut()
            .filter_map(|f| match f {
                Function::Net(n) => Some(n),
                _ => None,
            })
            .nth(k)
            .and_then(|n| n.take())
    })
}

/// Frames from the cards' networks, for the cards (by their numbers).
pub(crate) fn nics_give(frames: &[(u32, &[u8])]) {
    vm().smp.with_machine(|m| {
        // (frozen: the frames are lost, as on a wire)
        if m.frozen {
            return;
        }
        let mem = m.mem.clone();
        let mut cards: Vec<&mut VirtioNet> = m
            .pci
            .functions
            .iter_mut()
            .filter_map(|f| match f {
                Function::Net(n) => Some(n),
                _ => None,
            })
            .collect();
        for (k, f) in frames {
            if let Some(n) = cards.get_mut(*k as usize) {
                n.receive(f, &mem, &mut NoMsi);
            }
        }
    });
}
