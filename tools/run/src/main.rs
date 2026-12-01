//! The VM on the terminal, for development and the native tests (`tests/native.rs`): one machine of any
//! instruction set, its serial console on the terminal, run by the scheduler the browser uses (a thread per
//! processor, one that looks at the devices every millisecond, one that serves the files).
//!
//! ```text
//! tm-run --machine x86_64-q35|aarch64-virt|riscv64-virt [--engine interp|translate] [--hot N] [--idle-after MS]
//!        (--firmware CODE --vars VARS | --kernel KERNEL [--initrd INITRD] [--append ARGS])
//!        [--disk FILE]... [--cd ISO]... [--seed DIR] [--nic] [--screen vga|virtio]
//!        [--mem MiB] [--cpus N] [--cpu MODEL] [--seconds N] [--power-at N]
//! ```
//!
//! - `--engine interp` (the default): the reference runs every instruction. `translate`: guest code is translated to wasm,
//!   run by wasmtime (`tools/wasm-host`); `--hot` sets how often an entry is reached before its function is
//!   translated, `--idle-after` how long a built module may go unused before it is dropped (60,000 ms).
//!   `--return-above`: above how many slots taken the engine gives back those no unit needs (for tests: often).
//! - `--disk`: a qcow2 or raw image, written in place. `--cd`: a CD/DVD image, booted before the disks. `--seed`: the
//!   files of a directory as a cloud-init seed disk (read only). `--vars`: the firmware's variable store, written
//!   back when the run ends.
//! - `--nic`: a network card on a network of its own (DHCP and DNS from tm-netstack's services, no internet).
//! - `--cpu`: the CPU model, one of the machine kind's (`--machine-info` lists them; its default otherwise).
//! - `--seconds`: stop after that many seconds; `--power-at`: press the power button after that many.
//! - The terminal's input goes to the guest's serial console (a newline as a carriage return). Ctrl-\ is a break on
//!   the serial line: with the next key, a Magic SysRq request (on x86 to the 16550 even when the guest's virtio
//!   console takes the keys).
//! - When the console stays silent for `TM_SILENT` seconds (default 120), the machine's state is written to stderr
//!   (each processor's last exit, the interrupt controllers, the serial port, the virtio queues), and again every
//!   ten minutes while it lasts.
//! - `--machine-info`: print what the machine kind offers (JSON, as `machine.json` beside its browser module) and
//!   stop.
//! - Diagnosis: `TM_FIRMWARE_LOG` (the firmware's debug log on stderr, where the machine has one), `TM_WHERE` (the
//!   interpreter: where each processor is, every 5 s), the machine kinds' own (`TM_DUMP_DTB=<file>`,
//!   `TM_TRACE_FLASH`), and the engine's `TM_REFERENCE_STATS`, `TM_WASM_OPT`, `TM_DUMP_WASM`.
//!
//! The machine is built by its crate ([`tm_machine::Build`]); this tool only chooses the kind (`--machine`).

mod machine;

use std::io::Read;
use std::sync::mpsc::{Receiver, channel};

use tm_devices::Disk;
use tm_devices::qcow2::Qcow2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Interp,
    Translate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Vga,
    Virtio,
}

pub struct Args {
    pub engine: EngineKind,
    pub hot: Option<u32>,
    /// how long a built module may go unused before the translating engine drops it (ns; none: its own default)
    pub idle_after: Option<u64>,
    /// above how many units' slots the translating engine gives back those no unit needs (none: its own default)
    pub return_above: Option<u64>,
    pub firmware: Option<Vec<u8>>,
    /// the variable store's file and its bytes
    pub vars: Option<(String, Vec<u8>)>,
    pub kernel: Option<Vec<u8>>,
    pub initrd: Option<Vec<u8>>,
    pub append: Option<String>,
    pub disks: Vec<String>,
    pub cds: Vec<String>,
    pub seed: Option<String>,
    pub nic: bool,
    pub screen: Option<Screen>,
    pub mem_mib: u64,
    pub cpus: usize,
    /// the CPU model (one of the machine kind's; none: its default)
    pub cpu_model: Option<String>,
    pub seconds: Option<u64>,
    pub power_at: Option<u64>,
    /// print what the machine kind offers, and stop
    pub info: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: tm-run --machine x86_64-q35|aarch64-virt|riscv64-virt [--engine interp|translate] [--hot N] [--idle-after MS] [--return-above SLOTS] \
         (--firmware CODE --vars VARS | --kernel KERNEL [--initrd INITRD] [--append ARGS]) [--disk FILE]... \
         [--cd ISO]... [--seed DIR] [--nic] [--screen vga|virtio] [--mem MiB] [--cpus N] [--cpu MODEL] [--seconds N] \
         [--power-at N]"
    );
    std::process::exit(2)
}

fn read(p: &str) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn main() {
    let mut kind = None;
    let mut a = Args {
        engine: EngineKind::Interp,
        hot: None,
        idle_after: None,
        return_above: None,
        firmware: None,
        vars: None,
        kernel: None,
        initrd: None,
        append: None,
        disks: Vec::new(),
        cds: Vec::new(),
        seed: None,
        nic: false,
        screen: None,
        mem_mib: 1024,
        cpus: 1,
        cpu_model: None,
        seconds: None,
        power_at: None,
        info: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| usage());
        match k.as_str() {
            "--machine" => kind = Some(v()),
            "--engine" => {
                a.engine = match v().as_str() {
                    "interp" => EngineKind::Interp,
                    "translate" => EngineKind::Translate,
                    _ => usage(),
                }
            }
            "--hot" => a.hot = Some(v().parse().unwrap_or_else(|_| usage())),
            "--idle-after" => {
                a.idle_after = Some(v().parse::<u64>().unwrap_or_else(|_| usage()) * 1_000_000)
            }
            "--return-above" => a.return_above = Some(v().parse().unwrap_or_else(|_| usage())),
            "--firmware" => a.firmware = Some(read(&v())),
            "--vars" => {
                let p = v();
                a.vars = Some((p.clone(), read(&p)));
            }
            "--kernel" => a.kernel = Some(read(&v())),
            "--initrd" => a.initrd = Some(read(&v())),
            "--append" => a.append = Some(v()),
            "--disk" => a.disks.push(v()),
            "--cd" => a.cds.push(v()),
            "--seed" => a.seed = Some(v()),
            "--nic" => a.nic = true,
            "--screen" => {
                a.screen = Some(match v().as_str() {
                    "vga" => Screen::Vga,
                    "virtio" => Screen::Virtio,
                    _ => usage(),
                })
            }
            "--mem" => a.mem_mib = v().parse().unwrap_or_else(|_| usage()),
            "--cpus" => a.cpus = v().parse().unwrap_or_else(|_| usage()),
            "--cpu" => a.cpu_model = Some(v()),
            "--seconds" => a.seconds = Some(v().parse().unwrap_or_else(|_| usage())),
            "--power-at" => a.power_at = Some(v().parse().unwrap_or_else(|_| usage())),
            "--machine-info" => a.info = true,
            _ => usage(),
        }
    }
    if !a.info
        && (a.firmware.is_some() != a.vars.is_some() || a.firmware.is_some() == a.kernel.is_some())
    {
        usage();
    }
    // the machine kinds this tool runs, each on its instruction set's translating and interpreting engines: one line
    // each
    match kind.as_deref() {
        #[cfg(feature = "x86_64-q35")]
        Some("x86_64-q35") => machine::run::<
            tm_platform_x86_64_q35::Machine,
            tm_cpu_x86_64::engine::TranslatingEngine<tm_cpu_x86_64::engine::X86>,
            tm_cpu_x86_64::engine::interpreting::Interpreting,
        >(a),
        #[cfg(feature = "aarch64-virt")]
        Some("aarch64-virt") => machine::run::<
            tm_platform_aarch64_virt::Machine,
            tm_engine::dispatch::TranslatingEngine<tm_cpu_aarch64::engine::Arm>,
            tm_cpu_aarch64::engine::Interpreting,
        >(a),
        #[cfg(feature = "riscv64-virt")]
        Some("riscv64-virt") => machine::run::<
            tm_platform_riscv64_virt::Machine,
            tm_engine::dispatch::TranslatingEngine<tm_cpu_riscv64::engine::Rv>,
            tm_cpu_riscv64::engine::Interpreting,
        >(a),
        _ => usage(),
    }
}

/// A disk image in a raw file, read and written in place.
pub struct RawFile(std::fs::File);

impl Disk for RawFile {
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

/// A disk: a qcow2 image (with the image it is over, if any: its backing file, named relative to the image's
/// directory as qemu-img names it, opened only to be read), or else a raw one; and its size in bytes.
/// (An image over another opened alone fails every read of what it does not hold: a machine's firmware finds
/// no system on the disk. The machines open the chain too.)
pub fn open_disk(p: &str) -> (Box<dyn Disk + Send>, u64) {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(p)
        .unwrap_or_else(|e| panic!("{p}: {e}"));
    let mut magic = [0u8; 4];
    use std::os::unix::fs::FileExt;
    let qcow2 = f.read_exact_at(&mut magic, 0).is_ok() && magic == *b"QFI\xfb";
    if qcow2 {
        let dir = std::path::Path::new(p)
            .parent()
            .map(|d| d.to_path_buf())
            .unwrap_or_default();
        let q = Qcow2::open_chain(f, &mut |name| {
            std::fs::File::open(dir.join(name))
                .map_err(|e| eprintln!("{p}: the image it is over, {name}: {e}"))
                .ok()
        })
        .unwrap_or_else(|e| panic!("{p}: {e}"));
        let n = q.size();
        (Box::new(q), n)
    } else {
        let n = f.metadata().unwrap().len();
        (Box::new(RawFile(f)), n)
    }
}

/// A CD/DVD image (read only) and its size.
pub fn open_cd(p: &str) -> (Box<dyn Disk + Send>, u64) {
    let f = std::fs::File::open(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let n = f.metadata().unwrap().len();
    (Box::new(tm_devices::RawImage(f)), n)
}

/// The cloud-init seed disk: the files of `dir` in a FAT volume labelled `cidata`.
pub fn seed_volume(dir: &str) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{dir}: {e}"))
        .flatten()
        .map(|e| {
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
    tm_devices::fat::volume("cidata", &list).expect("the seed files fit")
}

/// The terminal's input, a byte at a time, read by a thread (a newline is sent as a carriage return).
pub fn terminal() -> Receiver<u8> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        while std::io::stdin().read(&mut b).is_ok_and(|n| n == 1) {
            if tx.send(if b[0] == b'\n' { b'\r' } else { b[0] }).is_err() {
                break;
            }
        }
    });
    rx
}

/// The network of `--nic`: tm-netstack's services (DHCP, DNS) for the machine's one card.
pub struct Network(tm_netstack::Services);

impl Default for Network {
    fn default() -> Network {
        Network::new()
    }
}

impl Network {
    pub fn new() -> Network {
        let subnet = std::net::Ipv4Addr::new(10, 0, 2, 0);
        let config = tm_netstack::Config {
            subnet,
            prefix: 24,
            mac: tm_netstack::gateway_mac(subnet.into(), 24),
        };
        Network(tm_netstack::Services::new(config, Vec::new(), now_ms()))
    }

    /// The card's frames to the services, theirs to the card.
    pub fn exchange(
        &mut self,
        mut take: impl FnMut() -> Option<Vec<u8>>,
        mut give: impl FnMut(&[u8]),
    ) {
        let now = now_ms();
        while let Some(f) = take() {
            self.0.input(&f, now);
        }
        self.0.poll(now);
        while let Some(f) = self.0.output() {
            give(&f);
        }
    }
}

/// Watches the console: when nothing came out for a while, it is time to describe the machine.
pub struct Silence {
    last: std::sync::Arc<std::sync::atomic::AtomicU64>,
    after_ms: u64,
    told: u64,
}

impl Silence {
    pub fn new() -> Silence {
        let secs: u64 = std::env::var("TM_SILENT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120);
        Silence {
            last: std::sync::Arc::new(now_ms().into()),
            after_ms: secs * 1000,
            told: 0,
        }
    }
    /// What the console's writer marks output with.
    pub fn marker(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        self.last.clone()
    }
    /// Output came.
    pub fn heard(&self) {
        self.last
            .store(now_ms(), std::sync::atomic::Ordering::Relaxed);
    }
    /// Silent for long enough, and not said lately: how long, in seconds.
    pub fn due(&mut self) -> Option<u64> {
        let now = now_ms();
        let quiet = now - self.last.load(std::sync::atomic::Ordering::Relaxed);
        if quiet < self.after_ms || now - self.told < 600_000 {
            return None;
        }
        self.told = now;
        Some(quiet / 1000)
    }
}

impl Default for Silence {
    fn default() -> Silence {
        Silence::new()
    }
}

/// The MAC address of `--nic`'s card.
pub const MAC: [u8; 6] = [0x52, 0x54, 0, 0x12, 0x34, 0x56];

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// Write the blocks of the variable store the firmware changed back into its file.
pub fn write_vars(path: &str, dirty: Vec<(usize, Vec<u8>)>) {
    if dirty.is_empty() {
        return;
    }
    let mut v = read(path);
    for (at, bytes) in dirty {
        v[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    std::fs::write(path, v).unwrap_or_else(|e| panic!("{path}: {e}"));
}
