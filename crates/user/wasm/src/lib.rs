//! The program product's devices as one wasm module for the browser (`cargo xtask wasm user` writes
//! `apps/vm/public/user/devices.wasm`, and `devices-64.wasm` for a 64-bit guest memory): io's devices
//! (`tm_devices`) on a PCI bus behind an ECAM window, as Linux's generic PCI host finds them (`pci-host-ecam-generic`), in
//! the device tree this module writes for the kernel; their messages (MSI-X) go to the CPUs (the kernel's
//! arch/wasm/kernel/msi.c); a thread of its own serves the disks.
//!
//! Every thread that reaches the devices has an instance on this module's memory: a CPU's thread (the kernel reads and
//! writes the devices' registers: `tm_u_mmio_read`, `tm_u_mmio_write`), the disk's (`tm_u_run_disk`) and the
//! network's (the network cards' frames, their networks' services, the relay: `tm_net_host`'s exports). The devices
//! reach the guest's RAM through their port on it (`PhysMem`), which tells the engine of what they write there (it may
//! be a program's code).
#![cfg(target_family = "wasm")]

mod storage;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tm_devices::pci::{Bus, Function};
use tm_devices::qcow2::{Qcow2, Storage};
use tm_devices::virtio::input::InputKind;
use tm_devices::virtio::scsi::{ScsiDone, VirtioScsi, execute_read};
use tm_devices::virtio::{self, VirtioBlk, VirtioGpu, VirtioInput, VirtioNet, VirtioSerial};
use tm_devices::{Disk, Msi, RawDisk, ReadOnlyDisk, Signal, ecam, fdt::Fdt};
use tm_engine_api::{MapChange, PhysMem, Region, WriteObserver};
use tm_memory::guest;

use storage::HostStorage;

#[link(wasm_import_module = "engine")]
unsafe extern "C" {
    fn tm_engine_written(addr: u64, len: u64);
    fn tm_engine_change(kind: u32, a: u64, b: u64, c: u64) -> u32;
    fn tm_vcpu_kick(k: u32, reason: u32);
}

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// a line for the page's log
    fn host_log(ptr: *const u8, len: usize);
    /// wake whoever waits on the 32-bit word at `at` in the guest's memory
    fn host_guest_notify(at: u64);
}

fn log(text: &str) {
    unsafe { host_log(text.as_ptr(), text.len()) }
}

/// The physical map above the RAM (which is at 0 and may be as large as the guest's memory allows): the ECAM window of
/// bus 0, then the window the devices' BARs are in (64-bit, as the virtio devices' BAR 0 is).
pub const ECAM: u64 = 1 << 44;
pub const ECAM_SIZE: u64 = 1 << 20;
pub const MMIO: u64 = ECAM + (1 << 32);
pub const MMIO_SIZE: u64 = 1 << 32;

/// A device's message: this address, with the CPU in bits 12..19, and the number in the data (the kernel's msi.c).
const MSI_ADDR: u32 = 0xfee0_0000;
/// A CPU's area in the guest's memory (the kernel's `struct wasm_cpu_area`): its pending bits, its deadline, its
/// messages' bits.
const AREA_BYTES: u64 = 64;
const AREA_PENDING: u64 = 0;
const AREA_MSI: u64 = 16;
const IRQ_MSI: u64 = 1 << 1;
const MSI_VECTORS: u32 = 256;
/// `tm_vcpu_kick`'s reason: stop at the next instruction boundary (the kernel then takes the interrupt).
const KICK_STOP: u32 = 1;

struct Machine {
    mem: PhysMem,
    bus: Mutex<Bus>,
    signal: Arc<Signal>,
    /// each disk's size in bytes, in the order of its storage
    disks: Vec<u64>,
    /// the cloud-init seed's volume (a read-only disk after them)
    seed: Option<Vec<u8>>,
    cpus: u32,
    /// where the CPUs' areas are in the guest's memory (the kernel says: `tm_u_areas`)
    areas: AtomicU64,
    /// disk requests the disks' thread took and has not completed
    in_flight: AtomicU32,
    /// the CD/DVD drives: the size of the image each holds (none: empty)
    cds: Vec<Option<u64>>,
    /// the RAM's bytes, at 0 (the store's first part)
    ram: u64,
}

static MACHINE: OnceLock<Machine> = OnceLock::new();
/// The machine is being saved (`tm_u_save`): the devices change nothing in the guest's memory (frames from the
/// network are dropped, as a card with no room drops them; the disks take no requests) until `tm_u_thaw`.
static FROZEN: AtomicBool = AtomicBool::new(false);
static DISKS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static NICS: Mutex<Vec<[u8; 6]>> = Mutex::new(Vec::new());
static SEED: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// The CD/DVD drives (`tm_u_cd`): each the size of the image it holds, or none (empty).
static CDS: Mutex<Vec<Option<u64>>> = Mutex::new(Vec::new());
/// The machine has a screen (`tm_u_screen`): its GPU offers 3D (VirGL) if this is true, and the guest's Vulkan (Venus)
/// with a pool of these bytes (0: none).
static SCREEN: Mutex<Option<(bool, u64)>> = Mutex::new(None);

/// Where the GPU's host visible region is (the guest's Vulkan maps the renderer's blobs there, and programs reach them
/// through their page tables): within the processors' 40-bit physical addresses, which the PCI window above the ECAM
/// is not, at 512 GiB as the system product's AArch64 machine has it, in a PCI window of its own.
const WINDOW: u64 = 1 << 39;
const WINDOW_SIZE: u64 = tm_devices::virtio::gpu::WINDOW_SIZE;

fn machine() -> &'static Machine {
    MACHINE.get().expect("tm_u_make has not run")
}

/// What the devices write in the guest's RAM: the engine forgets what it translated there.
struct ToldEngine;

impl WriteObserver for ToldEngine {
    fn written(&self, addr: u64, len: u64) {
        unsafe { tm_engine_written(addr, len) }
    }

    /// The engine's port on the guest's memory has a map of its own (in its module): it makes the same change (a
    /// GPU's blob placed in its host visible window, or taken out), so that programs reach the blob through it.
    fn map_changed(&self, change: MapChange) {
        let (kind, a, b, c) = match change {
            MapChange::Map(r) => (0, r.guest, r.len, r.offset),
            MapChange::Unmap(offset) => (1, offset, 0, 0),
            MapChange::Place(r) => (2, r.guest, r.len, r.offset),
            MapChange::Remove(guest) => (3, guest, 0, 0),
        };
        if unsafe { tm_engine_change(kind, a, b, c) } == 0 {
            log(&format!("the engine's map did not take {change:?}"));
        }
    }
}

/// The devices' messages, to the CPUs: the number's bit in the CPU's area, the CPU woken, its program stopped.
/// The machine was restored: its network cards ask the guest to announce itself when its messages can be taken.
static RESTORED: AtomicBool = AtomicBool::new(false);
/// The announcements still to ask for, and when the next is (ms, the page's clock): as QEMU's after a migration, a
/// few, further apart each time (the network a page starts may take its first frames late).
static ANNOUNCE: Mutex<(u32, f64)> = Mutex::new((0, 0.0));
const ANNOUNCE_ROUNDS: u32 = 5;

struct ToCpus;

impl Msi for ToCpus {
    fn msi(&mut self, addr: u32, data: u32) {
        let m = machine();
        let cpu = (addr >> 12) & 0xff;
        if addr & 0xfff0_0000 != MSI_ADDR || cpu >= m.cpus || data >= MSI_VECTORS {
            log(&format!(
                "a device's message to {addr:#x} ({data}) names no CPU's number"
            ));
            return;
        }
        let area = m.areas.load(SeqCst) + cpu as u64 * AREA_BYTES;
        if area < AREA_BYTES {
            return;
        }
        or64(area + AREA_MSI + (data / 64) as u64 * 8, 1 << (data % 64));
        or32(area + AREA_PENDING, IRQ_MSI);
        unsafe {
            host_guest_notify(area + AREA_PENDING);
            tm_vcpu_kick(cpu, KICK_STOP);
        }
    }
}

fn or64(at: u64, bits: u64) {
    let mut old = guest::tm_guest_atomic_get64(at);
    loop {
        let seen = guest::tm_guest_cmpxchg64(at, old, old | bits);
        if seen == old {
            return;
        }
        old = seen;
    }
}

fn or32(at: u64, bits: u64) {
    let mut old = guest::tm_guest_get32(at);
    loop {
        let seen = guest::tm_guest_cmpxchg32(at, old, old | bits);
        if seen == old {
            return;
        }
        old = seen;
    }
}

/// A network card with the MAC address of the 6 bytes at `mac` in this module's memory (before `tm_u_make`; in their
/// order: card 0, 1, ...). Its frames go through the network thread (`packages/io/net` on this
/// module's `tm_net_*`, `tm_services_*`, `tm_gw_*` and `tm_relay_*`: `tm_net_host`), as the system product's.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_nic(mac: *const u8) {
    let mac: [u8; 6] = unsafe { std::slice::from_raw_parts(mac, 6) }
        .try_into()
        .unwrap();
    NICS.lock().unwrap().push(mac);
}

/// The next frame card `k` sent.
fn nic_take(k: usize) -> Option<Vec<u8>> {
    let mut bus = machine().bus.lock().unwrap();
    bus.nets_mut().nth(k).and_then(|n| n.take())
}

/// Frames from the cards' networks, for the cards (by their numbers).
fn nics_give(frames: &[(u32, &[u8])]) {
    if FROZEN.load(SeqCst) {
        return;
    }
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    for (k, f) in frames {
        if let Some(n) = bus.nets_mut().nth(*k as usize) {
            n.receive(f, &m.mem, &mut ToCpus);
        }
    }
}

/// A disk of `bytes` bytes, storage `k`'s image (before `tm_u_make`; in their order).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_disk(bytes: u64) {
    DISKS.lock().unwrap().push(bytes);
}

/// The images disks are over (their backing files), each a storage after the disks' and the drives': the image named
/// by `len` bytes at `name` is `storage`.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_below(storage: u32, name: *const u8, len: usize) {
    // SAFETY: the page wrote `len` bytes at `name` (`tm_alloc`)
    let name =
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name, len) }).into_owned();
    BELOW.lock().unwrap().push((name, storage));
}

/// The images below the disks: their names and storages.
static BELOW: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

/// Open the qcow2 image in `storage`, and the images it is over, each from the storage of its name.
fn open_qcow2(storage: u32, depth: u32) -> Result<Qcow2<HostStorage>, String> {
    let mut image = Qcow2::open(HostStorage(storage)).map_err(|e| e.to_string())?;
    if let Some(name) = image.backing_name() {
        let below = BELOW
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| n == name)
            .map(|&(_, s)| s);
        let Some(below) = below else {
            return Err(format!("the image it is over ({name}) is not given"));
        };
        // (a chain that comes round again would never end)
        if depth > 16 {
            return Err("its images below are more than 16 deep".into());
        }
        image.set_backing(Box::new(open_qcow2(below, depth + 1)?));
    }
    Ok(image)
}

/// The cloud-init seed (NoCloud): its files, `len` bytes at `packed` in this module's memory, each its name's length
/// and name, its length and bytes (lengths 32-bit little-endian), as the system product's machine takes them; a FAT
/// volume labelled CIDATA of them is a read-only disk after the others (before `tm_u_make`). 0: they do not fit a
/// volume.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_seed(packed: *const u8, len: usize) -> u32 {
    let packed = unsafe { std::slice::from_raw_parts(packed, len) };
    let mut pieces = Vec::new();
    let mut at = 0usize;
    while let Some(n) = packed.get(at..at + 4) {
        let n = u32::from_le_bytes(n.try_into().unwrap()) as usize;
        let Some(piece) = packed.get(at + 4..at + 4 + n) else {
            break;
        };
        pieces.push(piece);
        at += 4 + n;
    }
    let files: Vec<(String, &[u8])> = pieces
        .chunks_exact(2)
        .map(|p| (String::from_utf8_lossy(p[0]).into_owned(), p[1]))
        .collect();
    let list: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    match tm_devices::fat::volume("cidata", &list) {
        Some(v) => {
            *SEED.lock().unwrap() = Some(v);
            1
        }
        None => 0,
    }
}

/// A CD/DVD drive, before `tm_u_make`, holding an image of `bytes` (0: empty): a virtio SCSI host with its drive, as
/// the system product's AArch64 machine has them. The images are the storage after the disks' (their order).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_cd(bytes: u64) {
    CDS.lock().unwrap().push((bytes > 0).then_some(bytes));
}

/// The machine has a screen, before `tm_u_make`: a virtio GPU (with 3D, VirGL, if `three_d` is 1: the page's GPU
/// worker renders it; and with a pool of `pool` bytes, the guest's Vulkan, Venus: the pool is after the RAM in the
/// guest's memory, its blobs mapped in the GPU's host visible region), the tablet and the keyboard (virtio input), as
/// the system product's AArch64 machine has them.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_screen(three_d: u32, pool: u64) {
    *SCREEN.lock().unwrap() = Some((three_d == 1, if three_d == 1 { pool } else { 0 }));
}

/// Make the machine's devices for `cpus` CPUs and a RAM of `ram` bytes at 0 in the guest's memory (then the Vulkan
/// pool, if the screen has one): a virtio disk for each disk given (device 1 on), the seed's, a virtio network card for
/// each card given, the CD/DVD drives, then the screen's devices if it has one (`tm_u_screen`), each's BAR in the
/// window above the ECAM's.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_make(ram: u64, cpus: u32) {
    let screen = *SCREEN.lock().unwrap();
    let pool = screen.map_or(0, |(_, pool)| pool);
    let mem = PhysMem::in_guest_memory(
        0,
        ram + pool,
        vec![Region {
            guest: 0,
            len: ram,
            offset: 0,
        }],
        Some(Arc::new(ToldEngine)),
    );
    let disks = std::mem::take(&mut *DISKS.lock().unwrap());
    let seed = SEED.lock().unwrap().take();
    let signal = Arc::new(Signal::default());
    let mut bus = Bus::default();
    let sizes = disks
        .iter()
        .map(|&b| (b, false))
        .chain(seed.iter().map(|v| (v.len() as u64, true)));
    let mut k = 0;
    for (bytes, read_only) in sizes {
        let bar = MMIO + k as u64 * virtio::BAR_SIZE;
        bus.add(
            k as u8 + 1,
            Function::Blk(VirtioBlk::new(bytes, signal.clone(), bar, read_only)),
        );
        k += 1;
    }
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(tm_net_host::wake);
    for mac in std::mem::take(&mut *NICS.lock().unwrap()) {
        let bar = MMIO + k as u64 * virtio::BAR_SIZE;
        bus.add(
            k as u8 + 1,
            Function::Net(VirtioNet::new(mac, bar, wake.clone())),
        );
        k += 1;
    }
    let cds = std::mem::take(&mut *CDS.lock().unwrap());
    for &image in &cds {
        let bar = MMIO + k as u64 * virtio::BAR_SIZE;
        bus.add(
            k as u8 + 1,
            Function::Scsi(VirtioScsi::new(image, signal.clone(), bar)),
        );
        k += 1;
    }
    if let Some((three_d, pool)) = screen {
        let mut venus = (pool > 0).then(|| tm_devices::virtio::gpu::Venus {
            mem: mem.clone(),
            pool_offset: ram,
            pool,
            window: WINDOW,
        });
        for which in 0..3 {
            let bar = MMIO + k as u64 * virtio::BAR_SIZE;
            let f = match which {
                0 => Function::Gpu(VirtioGpu::new(bar, 1280, 800, three_d, venus.take())),
                1 => Function::Input(VirtioInput::new(bar)),
                _ => Function::Input(VirtioInput::keyboard(bar)),
            };
            bus.add(k as u8 + 1, f);
            k += 1;
        }
    }
    // the guest agent's port (last: a machine saved before it had the port restores every other device, by order)
    let bar = MMIO + k as u64 * virtio::BAR_SIZE;
    bus.add(k as u8 + 1, Function::Serial(VirtioSerial::new(bar)));
    tm_net_host::set_cards(tm_net_host::Cards {
        take: nic_take,
        give: nics_give,
    });
    let made = Machine {
        mem,
        bus: Mutex::new(bus),
        signal,
        disks,
        seed,
        cds,
        ram,
        cpus,
        areas: AtomicU64::new(0),
        in_flight: AtomicU32::new(0),
    };
    assert!(MACHINE.set(made).is_ok(), "tm_u_make runs once");
}

/// Where the CPUs' areas are in the guest's memory (the kernel's `wasm_cpu_areas`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_areas(at: u64) {
    machine().areas.store(at, SeqCst);
    if RESTORED.swap(false, SeqCst) {
        *ANNOUNCE.lock().unwrap() = (ANNOUNCE_ROUNDS, 0.0);
    }
}

/// The devices' look at the time (`now`, ms, the page's clock), as often as the screen's: a restored machine's cards
/// ask the guest to announce itself again.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_look(now: f64) {
    let mut a = ANNOUNCE.lock().unwrap();
    let (left, next) = *a;
    if left == 0 || now < next {
        return;
    }
    for n in machine().bus.lock().unwrap().nets_mut() {
        n.announce(&mut ToCpus);
    }
    // (50 ms, then 100 ms longer each time)
    *a = (
        left - 1,
        now + 50.0 + 100.0 * (ANNOUNCE_ROUNDS - left) as f64,
    );
}

/// Write the machine's device tree at `at` in the guest's memory (at most `room` bytes): the memory, the CPUs, the
/// command line (`len` bytes at `args` in this module's memory), random bytes for the kernel's generator (`seed_len`
/// at `seed`: a boot loader's `rng-seed`), the initramfs (none: 0, 0), the messages' controller and the PCI host.
/// Returns its size (0: it did not fit).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_device_tree(
    at: u64,
    room: u64,
    args: *const u8,
    len: usize,
    seed: *const u8,
    seed_len: usize,
    initrd_start: u64,
    initrd_end: u64,
) -> u64 {
    let m = machine();
    let args = unsafe { std::str::from_utf8(std::slice::from_raw_parts(args, len)) }.unwrap_or("");
    let seed = unsafe { std::slice::from_raw_parts(seed, seed_len) };
    let ram = m.ram;
    let mut f = Fdt::new();
    f.begin("");
    f.u32s("#address-cells", &[2]);
    f.u32s("#size-cells", &[2]);
    f.strings("compatible", &["tidemark,wasm"]);
    f.string("model", "tidemark wasm");

    f.begin("chosen");
    f.string("bootargs", args);
    if !seed.is_empty() {
        f.prop("rng-seed", seed);
    }
    if initrd_end > initrd_start {
        f.u64("linux,initrd-start", initrd_start);
        f.u64("linux,initrd-end", initrd_end);
    }
    // (the BARs are where this module placed them, inside the window: Linux takes them as they are)
    f.u32s("linux,pci-probe-only", &[1]);
    f.end();

    f.begin("memory@0");
    f.string("device_type", "memory");
    f.u32s("reg", &[0, 0, (ram >> 32) as u32, ram as u32]);
    f.end();

    f.begin("cpus");
    f.u32s("#address-cells", &[1]);
    f.u32s("#size-cells", &[0]);
    for k in 0..m.cpus {
        f.begin(&format!("cpu@{k}"));
        f.string("device_type", "cpu");
        f.u32s("reg", &[k]);
        f.end();
    }
    f.end();

    f.begin("msi");
    f.strings("compatible", &["tidemark,wasm-msi"]);
    // (Linux starts the interrupt controllers of the device tree: of_irq_init)
    f.empty("interrupt-controller");
    f.empty("msi-controller");
    f.u32s("phandle", &[1]);
    f.end();

    f.begin(&format!("pcie@{ECAM:x}"));
    f.strings("compatible", &["pci-host-ecam-generic"]);
    f.string("device_type", "pci");
    f.u32s("#address-cells", &[3]);
    f.u32s("#size-cells", &[2]);
    f.u32s("bus-range", &[0, 0]);
    f.u32s("linux,pci-domain", &[0]);
    f.empty("dma-coherent");
    f.u32s("msi-parent", &[1]);
    f.u32s(
        "reg",
        &[(ECAM >> 32) as u32, ECAM as u32, 0, ECAM_SIZE as u32],
    );
    // 64-bit memory, the same addresses on both sides; then the GPU's host visible region, prefetchable
    f.u32s(
        "ranges",
        &[
            0x0300_0000,
            (MMIO >> 32) as u32,
            MMIO as u32,
            (MMIO >> 32) as u32,
            MMIO as u32,
            (MMIO_SIZE >> 32) as u32,
            MMIO_SIZE as u32,
            0x4300_0000,
            (WINDOW >> 32) as u32,
            WINDOW as u32,
            (WINDOW >> 32) as u32,
            WINDOW as u32,
            (WINDOW_SIZE >> 32) as u32,
            WINDOW_SIZE as u32,
        ],
    );
    f.end();

    f.end();
    let dtb = f.finish();
    if dtb.len() as u64 > room {
        return 0;
    }
    guest::tm_guest_copy_in(at, dtb.as_ptr(), dtb.len());
    dtb.len() as u64
}

/// A read of `size` bytes at physical `addr`: the ECAM window (bus 0, function 0 of each device) or a device's BAR.
/// Nothing there reads as all ones, as on a PCI bus.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_mmio_read(addr: u64, size: u32) -> u64 {
    let ones = if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * size)) - 1
    };
    let mut bus = machine().bus.lock().unwrap();
    if (ECAM..ECAM + ECAM_SIZE).contains(&addr) {
        let (b, dev, func, reg) = ecam::decode(addr - ECAM);
        if b != 0 || func != 0 {
            return ones;
        }
        return match bus.cfg_read(dev as u8, reg & !3) {
            Some(dword) => ecam::part(dword, reg, size) as u64,
            None => ones,
        };
    }
    bus.mmio_read(addr, size).unwrap_or(ones)
}

/// A write of `size` bytes of `value` at physical `addr` (as `tm_u_mmio_read`; a write to nothing is dropped).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_mmio_write(addr: u64, size: u32, value: u64) {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if (ECAM..ECAM + ECAM_SIZE).contains(&addr) {
        let (b, dev, func, reg) = ecam::decode(addr - ECAM);
        if b == 0 && func == 0 {
            bus.cfg_write(dev as u8, reg, size, value as u32);
        }
        return;
    }
    bus.mmio_write(addr, size, value, &m.mem, &mut ToCpus);
}

fn gpu(bus: &mut Bus) -> Option<&mut VirtioGpu> {
    bus.devices.iter_mut().find_map(|d| match &mut d.function {
        Function::Gpu(g) => Some(g),
        _ => None,
    })
}

fn input(bus: &mut Bus, kind: InputKind) -> Option<&mut VirtioInput> {
    bus.devices.iter_mut().find_map(|d| match &mut d.function {
        Function::Input(i) if i.kind() == kind => Some(i),
        _ => None,
    })
}

/// What the scanout shows: (width, height, bytes a line, where its first pixel is, on the GPU worker's canvas).
fn shown(g: &VirtioGpu) -> Option<(u32, u32, u32, u64, bool)> {
    if let Some((w, h)) = g.screen_3d() {
        return Some((w, h, w * 4, 0, true));
    }
    let (w, h, stride, at) = g.screen()?;
    Some((w, h, stride, at as u64, false))
}

/// Where the screen's words are (`tm_devices::screen`), which the page draws from.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_display() -> *const AtomicU32 {
    tm_devices::screen::words()
}

/// The screen's look, as often as the page draws (its screen thread): the size the page would like (`width` x
/// `height`, 0: none), what the GPU worker did (3D), and the screen's words for the page.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_screen_look(width: u32, height: u32) {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return;
    }
    let tablet = input(&mut bus, InputKind::Tablet).is_some_and(|t| t.in_use()) as u32;
    let Some(g) = gpu(&mut bus) else {
        return;
    };
    if tm_devices::screen::preferred_changed(width, height) {
        g.set_preferred(width, height, &mut ToCpus);
    }
    g.poll(&m.mem, &mut ToCpus);
    let seen = shown(g);
    let (c, image) = g.cursor();
    let cursor = [c.shape, c.visible as u32, c.hot_x, c.hot_y, image as u32, 1];
    tm_devices::screen::publish_display(
        seen.map(
            |(width, height, stride, at, on_gpu)| tm_devices::screen::Shown {
                width,
                height,
                stride,
                at,
                in_guest: false,
                bpp: 32,
                on_gpu,
            },
        ),
        tablet,
        cursor,
    );
}

/// The words the GPU shares with the page's GPU worker's Vulkan renderer, or 0 if the machine does not offer the
/// guest's Vulkan.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_gpu_vulkan_link() -> usize {
    let mut bus = machine().bus.lock().unwrap();
    gpu(&mut bus)
        .and_then(|g| g.vulkan_link())
        .map_or(0, |p| p as usize)
}

/// The words a VirGL GPU shares with the page's GPU worker (its OpenGL renderer), or 0 if the machine has none.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_gpu_link() -> usize {
    let mut bus = machine().bus.lock().unwrap();
    gpu(&mut bus)
        .and_then(|g| g.link())
        .map_or(0, |p| p as usize)
}

/// The user's pointer at (`x`, `y`) in the screen's pixels, with these buttons (bit 0 left, 1 right, 2 middle): to
/// the tablet, once its driver runs.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_pointer(x: i32, y: i32, buttons: u32) {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return;
    }
    let size = gpu(&mut bus)
        .and_then(|g| shown(g))
        .map_or((1280, 800), |s| (s.0, s.1));
    if let Some(t) = input(&mut bus, InputKind::Tablet).filter(|t| t.in_use()) {
        t.pointer(
            x.max(0) as u32,
            y.max(0) as u32,
            size,
            buttons,
            &m.mem,
            &mut ToCpus,
        );
    }
}

/// The wheel turned `steps` (positive: toward the user).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_wheel(steps: i32) {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return;
    }
    if let Some(t) = input(&mut bus, InputKind::Tablet).filter(|t| t.in_use()) {
        t.wheel(-steps, &m.mem, &mut ToCpus);
    }
}

/// A key from the user: `len` (up to 4) scan code set 1 bytes, the first in the lowest byte of `bytes` (as the page
/// sends them): to the keyboard.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_key(bytes: u32, len: u32) {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return;
    }
    let b = bytes.to_le_bytes();
    if let Some(k) = input(&mut bus, InputKind::Keyboard) {
        k.key(&b[..len.min(4) as usize], &m.mem, &mut ToCpus);
    }
}

/// How many bytes the guest agent's port takes now (`tm_u_agent_send` takes no more).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_agent_room() -> usize {
    let m = machine();
    let bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return 0;
    }
    bus.serial().map_or(0, |a| a.room())
}

/// `len` bytes at `at` for the guest agent (qemu-ga, on the port `org.qemu.guest_agent.0`): how many it took (at
/// most `tm_u_agent_room()`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_agent_send(at: *const u8, len: usize) -> usize {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if FROZEN.load(SeqCst) {
        return 0;
    }
    // SAFETY: the page wrote `len` bytes at `at` (`tm_alloc`)
    let bytes = unsafe { std::slice::from_raw_parts(at, len) };
    bus.serial_mut()
        .map_or(0, |a| a.send(bytes, &m.mem, &mut ToCpus))
}

/// What the guest agent wrote, up to `cap` bytes into `at`: how many.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_agent_take(at: *mut u8, cap: usize) -> usize {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    let Some(a) = bus.serial_mut() else {
        return 0;
    };
    let n = a.out.len().min(cap);
    // SAFETY: the page gave `cap` bytes at `at` (`tm_alloc`)
    unsafe { std::ptr::copy_nonoverlapping(a.out.as_ptr(), at, n) };
    a.out.drain(..n);
    n
}

/// Serve the disks on the calling thread (a thread of its own), for as long as the machine runs: their requests
/// (raised by a queue's notification) run against the images, and their completion interrupts the driver. The
/// images are storage 0, 1, ... (qcow2 or raw: the page's `host_storage_*`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_run_disk() -> i32 {
    let m = machine();
    let mut images: Vec<Box<dyn Disk>> = Vec::new();
    for (k, &bytes) in m.disks.iter().enumerate() {
        let mut probe = HostStorage(k as u32);
        let mut magic = [0u8; 4];
        let qcow2 = probe.read_at(0, &mut magic).is_ok() && &magic == b"QFI\xfb";
        let image: Box<dyn Disk> = if qcow2 {
            match open_qcow2(k as u32, 0) {
                Ok(i) if i.size() == bytes => Box::new(i),
                Ok(i) => {
                    log(&format!("disk {k} holds {} bytes, not {bytes}", i.size()));
                    return -1;
                }
                Err(e) => {
                    log(&format!("disk {k}: {e}"));
                    return -1;
                }
            }
        } else {
            Box::new(RawDisk(HostStorage(k as u32)))
        };
        images.push(image);
    }
    if let Some(v) = &m.seed {
        images.push(Box::new(ReadOnlyDisk(v.clone())));
    }
    // the CD/DVD drives' images (raw, as an ISO is), the storage after the disks'; none for an empty drive
    let mut next = m.disks.len() as u32;
    let mut cds: Vec<Option<Box<dyn Disk>>> = m
        .cds
        .iter()
        .map(|image| {
            image.map(|_| {
                next += 1;
                Box::new(RawDisk(HostStorage(next - 1))) as Box<dyn Disk>
            })
        })
        .collect();
    loop {
        if FROZEN.load(SeqCst) {
            m.signal.wait(Duration::from_millis(100));
            continue;
        }
        let requests: Vec<(u8, Vec<virtio::Request>)> = {
            let mut bus = m.bus.lock().unwrap();
            let taken: Vec<(u8, Vec<virtio::Request>)> = bus
                .devices
                .iter_mut()
                .filter_map(|d| match &mut d.function {
                    Function::Blk(b) => Some((d.dev, b.take_requests(&m.mem))),
                    _ => None,
                })
                .collect();
            // (under the bus's lock: a save sees them taken or done)
            let n: usize = taken.iter().map(|(_, r)| r.len()).sum();
            m.in_flight.fetch_add(n as u32, SeqCst);
            taken
        };
        // the CD/DVD drives' reads (each drive's, in the order of the drives)
        let reads = {
            let mut bus = m.bus.lock().unwrap();
            let mut reads = Vec::new();
            for (k, host) in bus.scsis_mut().enumerate() {
                for mut r in host.take_reads() {
                    r.drive = k;
                    reads.push(r);
                }
            }
            m.in_flight.fetch_add(reads.len() as u32, SeqCst);
            reads
        };
        if !reads.is_empty() {
            let done: Vec<ScsiDone> = reads
                .iter()
                .filter_map(|r| {
                    let image = cds.get_mut(r.drive)?.as_mut()?;
                    let (d, e) = execute_read(r, &m.mem, image.as_mut());
                    if let Some(e) = e {
                        log(&format!("CD/DVD drive {}: {e}", r.drive));
                    }
                    Some(d)
                })
                .collect();
            let mut bus = m.bus.lock().unwrap();
            let mut hosts: Vec<&mut VirtioScsi> = bus.scsis_mut().collect();
            for d in &done {
                if let Some(h) = hosts.get_mut(d.drive) {
                    h.complete(&m.mem, std::slice::from_ref(d), &mut ToCpus);
                }
            }
            m.in_flight.fetch_sub(reads.len() as u32, SeqCst);
        }
        if requests.iter().all(|(_, r)| r.is_empty()) {
            if reads.is_empty() {
                m.signal.wait(Duration::from_millis(100));
            }
            continue;
        }
        for (dev, reqs) in requests {
            if reqs.is_empty() {
                continue;
            }
            let disk = &mut images[dev as usize - 1];
            let done: Vec<virtio::Done> = reqs
                .iter()
                .map(|r| {
                    let (d, e) = virtio::execute(r, &m.mem, disk.as_mut());
                    if let Some(e) = e {
                        log(&format!("disk {}: {e}", dev - 1));
                    }
                    d
                })
                .collect();
            let mut bus = m.bus.lock().unwrap();
            if let Some(Function::Blk(b)) = bus.at_mut(dev) {
                b.complete(&m.mem, &done, &mut ToCpus);
            }
            m.in_flight.fetch_sub(done.len() as u32, SeqCst);
        }
    }
}

/// The devices' state, saved with the machine (Suspend: every CPU stopped), at `tm_u_saved`: its length; 0: not now
/// (a disk request is in flight); `u32::MAX`: not at all while the GPU's renderer holds the guest's 3D (what it keeps
/// in the browser's GPU is not part of the state, as for the system product's machine). From then the devices change
/// nothing in the guest's memory (`FROZEN`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_save() -> u32 {
    let m = machine();
    let mut bus = m.bus.lock().unwrap();
    if m.in_flight.load(SeqCst) != 0 {
        return 0;
    }
    if gpu(&mut bus).is_some_and(|g| g.renderer_in_use()) {
        return u32::MAX;
    }
    FROZEN.store(true, SeqCst);
    let mut out = Vec::new();
    ciborium::into_writer(&*bus, &mut out).expect("the devices' state can be written");
    let len = out.len() as u32;
    *SAVED.lock().unwrap() = out;
    len
}

static SAVED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// The machine was not saved after all: the devices go on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_thaw() {
    FROZEN.store(false, SeqCst);
    machine().signal.raise();
}

/// Where `tm_u_save` put the state.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_saved() -> *const u8 {
    SAVED.lock().unwrap().as_ptr()
}

/// Take the devices' saved state (`len` bytes at `at` in this module's memory), after `tm_u_make` with the same disks,
/// seed and cards. 0: it is not a state of these devices.
#[unsafe(no_mangle)]
pub extern "C" fn tm_u_restore(at: *const u8, len: usize) -> u32 {
    let m = machine();
    let bytes = unsafe { std::slice::from_raw_parts(at, len) };
    let saved: Bus = match ciborium::from_reader(bytes) {
        Ok(b) => b,
        Err(e) => {
            log(&format!("the devices' saved state cannot be read ({e})"));
            return 0;
        }
    };
    let mut bus = m.bus.lock().unwrap();
    if saved.kinds() != bus.kinds() {
        log("the devices' saved state is of other devices");
        return 0;
    }
    bus.restore(saved, &m.mem);
    // (the network it is on now has not seen the guest: its cards ask it to announce itself, once the CPUs' areas
    // take their messages: tm_u_areas)
    RESTORED.store(true, SeqCst);
    1
}

/// Memory for the page to give a thread as its stack and its thread-local block in this module.
#[unsafe(no_mangle)]
pub extern "C" fn tm_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}
