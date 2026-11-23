//! The VM as one wasm module.
//!
//! The host (`packages/runtime`) instantiates the module once per thread, all on one shared memory: a Worker per
//! processor (`tm_run_cpu`), one that looks at the devices every millisecond (`tm_poll`), and one that serves the
//! disk (`tm_run_disk`). The first instance builds the machine (`tm_boot`). Everything the VM needs from outside
//! comes through the `host_*` imports, which every instance has.
//!
//! The same module, on a memory of its own, also works on disk images outside a running machine ([`image`]).
#![cfg(target_arch = "wasm32")]

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use tm_devices::Signal;
use tm_devices::qcow2::Qcow2;
use tm_engine::FnEngine;
use tm_engine::host::CodeHost;
use tm_engine_api::{Engine, PhysMem, VcpuId};
use tm_isa_x86_64::ArchState;
use tm_platform_pc::{BootKind, DiskSpec, Firmware, GuestData, Host, Layout, NicSpec, Pc, boot};
use tm_vmm::End;
use tm_vmm::smp::Smp;

mod image;
mod internet;
mod net;
mod storage;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// monotonic time (ns)
    fn host_now_ns() -> f64;
    /// wall-clock time (ms since 1970)
    fn host_wall_ms() -> f64;
    fn host_console_out(ptr: *const u8, len: usize);
    /// console input available now: copies up to `len` bytes, returns how many
    fn host_console_in(ptr: *mut u8, len: usize) -> usize;
    /// 32 random bits
    fn host_random() -> u32;
    fn host_log(ptr: *const u8, len: usize);
    /// compile the module of `len` bytes at `at` in the store and put its function `f` into table index `index`;
    /// 0 = failed
    fn host_install(index: u32, at: f64, len: usize) -> i32;
    /// copy (ptr, len) into the store of built modules at `at`
    fn host_store_put(at: f64, ptr: *const u8, len: usize);
    /// bytes of the store of built modules
    fn host_store_bytes() -> f64;
    /// put the stub back into table index `index`
    fn host_clear(index: u32);
    /// make table index `index` exist (holding the stub if it is new)
    fn host_ensure(index: u32);
    /// the units' instances of this thread are to be given this as their base (the vCPU's block)
    fn host_set_base(at: u32);
    /// the first table index of the region for translated code (every index from there holds the stub or a unit)
    fn host_table_base() -> u32;
}

/// What an empty slot of the table of units holds: a call to it returns `EXITED`.
#[unsafe(no_mangle)]
pub extern "C" fn tm_stub() -> u32 {
    tm_engine::host::EXITED
}

/// Translated code lives in this module's own memory and function table; the JavaScript host compiles it.
struct JsSpace {
    ram_at: u64,
    arena: (u64, u64),
}

impl tm_engine::host::Space for JsSpace {
    fn base(&self) -> *mut u8 {
        // offsets in the linear memory are addresses
        std::ptr::null_mut()
    }
    fn ram_at(&self) -> u64 {
        self.ram_at
    }
    fn arena(&self) -> (u64, u64) {
        self.arena
    }
    fn shared_memory(&self) -> bool {
        true
    }
    fn code_host(&self) -> Box<dyn CodeHost> {
        Box::new(JsHost {
            tbase: unsafe { host_table_base() },
        })
    }
    fn store_bytes(&self) -> u64 {
        unsafe { host_store_bytes() as u64 }
    }
    fn store_put(&self, at: u64, wasm: &[u8]) {
        unsafe { host_store_put(at as f64, wasm.as_ptr(), wasm.len()) }
    }
}

struct JsHost {
    tbase: u32,
}

impl CodeHost for JsHost {
    fn set_base(&mut self, at: u32) {
        unsafe { host_set_base(at) }
    }
    fn table_base(&self) -> u32 {
        self.tbase
    }
    fn reserve(&mut self, slot: u32) {
        unsafe { host_clear(self.tbase + slot) }
    }
    fn reserve_once(&mut self, slot: u32) {
        unsafe { host_ensure(self.tbase + slot) }
    }
    fn install(&mut self, slot: u32, at: u64, len: u64) -> Result<(), String> {
        if unsafe { host_install(self.tbase + slot, at as f64, len as usize) } != 0 {
            Ok(())
        } else {
            Err("the host could not compile the module".into())
        }
    }
    fn clear(&mut self, slot: u32) {
        unsafe { host_clear(self.tbase + slot) }
    }
    fn call(&mut self, slot: u32) -> u32 {
        // SAFETY: a function pointer is a table index, and every index of the region holds a `() -> i32` function
        let f: extern "C" fn() -> u32 =
            unsafe { std::mem::transmute((self.tbase + slot) as usize) };
        f()
    }
}

/// Zeroed memory that is never freed.
fn leak(bytes: u64) -> u64 {
    let mut v = std::mem::ManuallyDrop::new(vec![0u8; bytes as usize]);
    v.as_mut_ptr() as u64
}

pub(crate) fn log(s: &str) {
    unsafe { host_log(s.as_ptr(), s.len()) }
}

struct WasmHost;

impl Host for WasmHost {
    fn firmware_log(&mut self, line: &str) {
        log(&format!("firmware: {line}"));
    }
    fn clock(&self) -> std::sync::Arc<dyn Fn() -> u64 + Send + Sync> {
        // Each thread has its own JavaScript clock (its own time origin, rounded on its own): read alone, one
        // processor could see a time earlier than one another processor has already seen. The guest's clocks must be
        // one clock for all processors, so no thread is given a time behind what any thread has been given.
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::sync::Arc::new(|| {
            let t = unsafe { host_now_ns() as u64 };
            LAST.fetch_max(t, std::sync::atomic::Ordering::SeqCst)
                .max(t)
        })
    }
    fn wall_ns(&mut self) -> u64 {
        unsafe { (host_wall_ms() * 1e6) as u64 }
    }
    fn console_out(&mut self, b: &[u8]) {
        unsafe { host_console_out(b.as_ptr(), b.len()) }
    }
    fn console_in(&mut self, buf: &mut [u8]) -> usize {
        unsafe { host_console_in(buf.as_mut_ptr(), buf.len()) }
    }
    fn random(&mut self) -> u64 {
        unsafe { ((host_random() as u64) << 32) | host_random() as u64 }
    }
}

struct Vm {
    engine: FnEngine,
    mem: PhysMem,
    smp: Smp,
    /// the state the first processor starts in (taken by its thread)
    first: Mutex<Option<ArchState>>,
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
    restored: Mutex<Option<Vec<Option<ArchState>>>>,
}

/// The machine's saved state, waiting for the host to take it (`tm_saved`).
static SAVED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

static VM: OnceLock<Vm> = OnceLock::new();

pub(crate) fn vm() -> &'static Vm {
    VM.get().expect("tm_boot has not run")
}

/// Memory for the host to copy a file into, or to give a thread as its stack.
#[unsafe(no_mangle)]
pub extern "C" fn tm_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// The room for the engine's own data, below the guest's RAM.
const ARENA: u64 = 512 << 20;

/// What the module holds of the guest's RAM and the firmware's code together: they are one allocation in the 32-bit
/// linear memory, and an allocation is smaller than 2 GiB there.
const MAX_BACKING: u64 = (2 << 30) - 1;
/// The display's frame buffer.
const VRAM: u64 = 16 << 20;

/// Build the machine `id` (its UUID comes from it) with `cpus` processors, `ram_mib` MiB of RAM and the disks whose
/// sizes are the `disks_len` numbers at `disks` (served by `tm_run_disk`), and, if `seed_len` > 0, a cloud-init seed
/// disk with the files packed at `seed` (each: its name's length and its name, its length and its bytes; lengths are
/// 32-bit little-endian), and `nics_len` network cards whose MAC addresses (6 bytes each) are at `nics` (their frames
/// go through the `tm_net_*` exports), and the user's fw_cfg files at `fw_cfg` (packed as the seed's files) and
/// SMBIOS OEM strings at `oem` (each its length and bytes). `screen`: 0 no display, 1 the standard VGA, 2 a virtio
/// GPU, 3 a virtio GPU with 3D (VirGL; the page runs the GPU worker, see `tm_gpu_link`). With firmware (`code_len` > 0: its code and its variable store, the files thread keeps the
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
        let uuid = tm_platform_pc::smbios::uuid_of(&String::from_utf8_lossy(
            std::slice::from_raw_parts(id, id_len),
        ));
        let ram = (ram_mib as u64) << 20;
        let cpus = cpus.max(1) as usize;
        // (the standard VGA's 16 MiB frame buffer is in the store after the firmware; a virtio GPU's resources are in
        // the module's own memory)
        let screen_device = match screen {
            1 => Some(tm_platform_pc::ScreenDevice::Vga),
            2 => Some(tm_platform_pc::ScreenDevice::VirtioGpu),
            3 => Some(tm_platform_pc::ScreenDevice::VirglGpu),
            _ => None,
        };
        let layout = Layout::new(ram, code.len() as u64, vars.len() as u64)
            .with_vram(if screen == 1 { VRAM } else { 0 });
        if layout.backing() > MAX_BACKING {
            log(&format!(
                "boot: {ram_mib} MiB of memory asked for; with the firmware's {} KiB and the screen's {} MiB, this engine \
                 holds at most {} MiB",
                code.len() >> 10,
                layout.vram >> 20,
                (MAX_BACKING - code.len() as u64 - layout.vram) >> 20
            ));
            return -1;
        }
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
        let mut specs: Vec<DiskSpec> = images
            .iter()
            .map(|&bytes| DiskSpec {
                bytes,
                read_only: false,
                seed: false,
            })
            .collect();
        if let Some(v) = &seed {
            specs.push(DiskSpec {
                bytes: v.len() as u64,
                read_only: true,
                seed: true,
            });
        }
        // the user's fw_cfg files (packed as the seed's files) and SMBIOS OEM strings (each its length and bytes)
        let Some(fw_cfg_files) = unpack_named(std::slice::from_raw_parts(fw_cfg, fw_cfg_len))
        else {
            log("boot: the fw_cfg items are not readable");
            return -1;
        };
        let guest = GuestData {
            fw_cfg: fw_cfg_files
                .into_iter()
                .map(|(n, d)| (n, d.to_vec()))
                .collect(),
            oem_strings: unpack_list(std::slice::from_raw_parts(oem, oem_len))
                .into_iter()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .collect(),
        };
        let signal = std::sync::Arc::new(Signal::default());
        let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(net::wake);
        let nic_specs: Vec<NicSpec> = std::slice::from_raw_parts(nics, nics_len * 6)
            .chunks_exact(6)
            .map(|m| NicSpec {
                mac: m.try_into().unwrap(),
                wake: wake.clone(),
            })
            .collect();
        let engine = FnEngine::new(
            Box::new(|ram| {
                // the engine's own data first: low addresses, which the compiler of translated code folds into its
                // instructions (above 2 GiB it cannot)
                let arena = leak(ARENA);
                let at = leak(ram);
                std::sync::Arc::new(JsSpace {
                    ram_at: at,
                    arena: (arena, arena + ARENA),
                }) as std::sync::Arc<dyn tm_engine::host::Space>
            }),
            tm_engine::HOT,
        );
        let mem = engine.new_ram(layout.backing(), layout.regions());
        // The heap the VM will need while it runs is taken from the host now, in one piece, and given back to the
        // allocator: the linear memory then does not grow while the guest runs. Each growth makes V8 update every
        // instance that uses the memory, and there is one per translated unit and processor.
        {
            let have = (core::arch::wasm32::memory_size(0) as u64) << 16;
            let room = ((4u64 << 30) - have).saturating_sub(96 << 20).min(1 << 30);
            let mut v = Vec::<u8>::new();
            let _ = v.try_reserve_exact(room as usize);
        }
        let firmware = !code.is_empty();
        let (pc, state) = if firmware {
            if mem.write(layout.code_base(), code).is_err() {
                log("boot: the firmware does not fit");
                return -1;
            }
            let fw = Firmware {
                vars: vars.to_vec(),
                boot_order: boot_order.clone(),
            };
            let pc = Pc::new(
                Box::new(WasmHost),
                mem.clone(),
                layout,
                cpus,
                uuid,
                &specs,
                &cd_sizes,
                signal.clone(),
                &nic_specs,
                guest.clone(),
                Some(fw),
                screen_device,
            );
            log(&format!(
                "{cpus} processors, {ram_mib} MiB, UEFI firmware of {} KiB",
                code.len() >> 10
            ));
            (pc, ArchState::default())
        } else {
            let pc = Pc::new(
                Box::new(WasmHost),
                mem.clone(),
                layout,
                cpus,
                uuid,
                &specs,
                &cd_sizes,
                signal.clone(),
                &nic_specs,
                guest.clone(),
                None,
                screen_device,
            );
            let (state, info) = match boot::load_linux(
                &mem,
                &layout,
                &pc.acpi_machine(),
                &pc.smbios(),
                kernel,
                initrd,
                &cmdline,
            ) {
                Ok(x) => x,
                Err(e) => {
                    log(&format!("boot: {e}"));
                    return -1;
                }
            };
            log(&format!(
                "{cpus} processors, {ram_mib} MiB, kernel at {:#x}, boot protocol {:#x}",
                info.load_addr, info.protocol
            ));
            (pc, state)
        };
        let smp = Smp::new(pc, cpus);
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
                backing: layout.backing(),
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

/// Run processor `k` on the calling thread, until the machine stops.
#[unsafe(no_mangle)]
pub extern "C" fn tm_run_cpu(k: u32) {
    let v = vm();
    let k = k as usize;
    // a restored machine: each processor from its saved state (none: it waits for its startup IPI as at boot)
    let restored = v
        .restored
        .lock()
        .unwrap()
        .as_mut()
        .map(|cpus| cpus[k].take());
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

/// Named pieces packed as `tm_boot` takes them: for each, its name's length and name, its length and bytes (lengths
/// 32-bit little-endian). None: cut short.
fn unpack_named(packed: &[u8]) -> Option<Vec<(String, &[u8])>> {
    let pieces = unpack_list(packed);
    if pieces.len() % 2 != 0 {
        return None;
    }
    pieces
        .chunks_exact(2)
        .map(|p| Some((String::from_utf8(p[0].to_vec()).ok()?, p[1])))
        .collect()
}

/// Pieces packed one after another, each its length (32-bit little-endian) and bytes. (A piece cut short ends it.)
fn unpack_list(packed: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(len) = packed.get(at..at + 4) {
        let n = u32::from_le_bytes(len.try_into().unwrap()) as usize;
        let Some(piece) = packed.get(at + 4..at + 4 + n) else {
            break;
        };
        out.push(piece);
        at += 4 + n;
    }
    out
}

/// The cloud-init seed's volume from the packed files (see `tm_boot`).
fn seed_volume(packed: &[u8]) -> Option<Vec<u8>> {
    let files = unpack_named(packed)?;
    let list: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    tm_devices::fat::volume("cidata", &list)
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
    let served = tm_vmm::disk::serve(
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
        v.smp.with_machine(|pc| {
            pc.console_size(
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
                .with_machine(|pc| pc.gpu.as_ref().is_some_and(|g| g.renderer_in_use())) =>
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
        v.smp.with_machine(|pc| pc.power_button());
    }
    v.smp.poll();
    // the screen, for the page: what the guest shows and where; the size the page would like
    let seen = v.smp.with_machine(|pc| {
        let want = (screen_w, screen_h);
        if screen_w > 0 && *PREFERRED.lock().unwrap() != want {
            *PREFERRED.lock().unwrap() = want;
            pc.prefer_screen(screen_w, screen_h);
        }
        pc.screen()
    });
    let (tablet, cursor) = v.smp.with_machine(|pc| {
        let tablet = pc.tablet.as_ref().is_some_and(|t| t.in_use()) as u32;
        // the virtio GPU's cursor: its image is the device's, at a stable address while the machine runs
        let cursor = pc.gpu.as_ref().map_or([0; 6], |g| {
            let (c, image) = g.cursor();
            [c.shape, c.visible as u32, c.hot_x, c.hot_y, image as u32, 1]
        });
        (tablet, cursor)
    });
    let mut words = [0u32; DISPLAY_WORDS - 1];
    if let Some(s) = seen {
        words[..6].copy_from_slice(&[1, s.width, s.height, s.stride, s.at as u32, s.bpp]);
    }
    words[6] = tablet;
    words[7..13].copy_from_slice(&cursor);
    words[13] = seen.is_some_and(|s| s.on_gpu) as u32;
    if DISPLAY[1..]
        .iter()
        .zip(words)
        .any(|(d, w)| d.load(SeqCst) != w)
    {
        for (d, w) in DISPLAY[1..].iter().zip(words) {
            d.store(w, SeqCst);
        }
        DISPLAY[0].fetch_add(1, SeqCst);
    }
    v.smp.stopped() as u32
}

/// What the screen shows, for the page (it reads these words): a count of changes, whether a mode is set, width,
/// height, bytes a line, where the first pixel is (in this module's memory), bits a pixel, whether the guest uses the
/// tablet (else the pointer moves the PS/2 mouse: the page captures the pointer and sends its motion); then the
/// virtio GPU's cursor: a count of its image's changes, whether it is shown, its hot spot (x, y), where its 64 x 64
/// B, G, R, A image is, and 1 if the display has a cursor of its own (a virtio GPU); then 1 if the screen is on the
/// GPU worker's canvas (a VirGL GPU showing a resource of the renderer's).
const DISPLAY_WORDS: usize = 15;
static DISPLAY: [AtomicU32; DISPLAY_WORDS] = [const { AtomicU32::new(0) }; DISPLAY_WORDS];
static PREFERRED: Mutex<(u32, u32)> = Mutex::new((0, 0));

/// The words a VirGL GPU shares with the page's GPU worker (crates/devices/src/virtio/gpu/virgl.rs `link`), or 0 if
/// the machine has none.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_link() -> u32 {
    vm().smp.with_machine(|pc| {
        pc.gpu
            .as_ref()
            .and_then(|g| g.link())
            .map_or(0, |p| p as u32)
    })
}

/// Where the screen's words are (see `DISPLAY`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_display() -> *const AtomicU32 {
    DISPLAY.as_ptr()
}

/// The user's pointer at (`x`, `y`) in the screen's pixels, with these buttons (bit 0 left, 1 right, 2 middle).
#[unsafe(no_mangle)]
pub extern "C" fn tm_pointer(x: i32, y: i32, buttons: u32) {
    vm().smp.with_machine(|pc| pc.pointer(x, y, buttons));
}

/// The pointer moved by (`dx`, `dy`) screen pixels with these buttons, captured by the page: the PS/2 mouse.
#[unsafe(no_mangle)]
pub extern "C" fn tm_mouse(dx: i32, dy: i32, buttons: u32) {
    vm().smp.with_machine(|pc| pc.mouse(dx, dy, buttons));
}

/// The wheel turned `steps` (positive: toward the user).
#[unsafe(no_mangle)]
pub extern "C" fn tm_wheel(steps: i32) {
    vm().smp.with_machine(|pc| pc.wheel(steps));
}

/// A key from the user: `len` (up to 4) scan code set 1 bytes, the first in the lowest byte of `bytes`. Returns 0
/// when the guest is not ready for it (it has not read the last key, or holds the keyboard): the caller offers it
/// again later.
#[unsafe(no_mangle)]
pub extern "C" fn tm_key(bytes: u32, len: u32) -> u32 {
    let b = bytes.to_le_bytes();
    vm().smp
        .with_machine(|pc| pc.key(&b[..len.min(4) as usize])) as u32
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
        End::Dead { rip } => {
            log(&format!("halted with interrupts disabled at {rip:#x}"));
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

/// Where guest memory's store is in this module's memory and how long it is, written to `place` (two u32): the host
/// saves it (Suspend) and fills it before `tm_restore`.
///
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
    let saved = match tm_platform_pc::SavedState::decode(bytes) {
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
