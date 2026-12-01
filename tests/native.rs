//! Booting a machine natively, the same way for every instruction set.
//!
//! `interp_and_translation_agree`: a kernel and a small initramfs (tests/fixtures/initramfs/init, run by Debian's static
//! busybox, `busybox-<Debian's name>` in `TM_IMAGES`, with the kernel `linux-<Debian's name>`) started directly with each engine, two
//! processors: the same computations, the same output, by the interpreter and by translated code. No guest timeout
//! can intervene (a cloud image's systemd gives up on devices after 90 s, which the interpreter cannot meet).
//!
//! `every_engine_answers_alike`: `tm-run` (built with
//! `cargo build --release -p tm-run`) boots Debian 13's genericcloud image through UEFI with two processors, a
//! network card and the cloud-init seed of tests/fixtures/cloud-init; the test logs in on the serial console, asks
//! the guest the same questions, and powers it off. Every run must answer alike (but for the machine's name for its
//! instruction set), whichever engine ran it.
//!
//! It needs the images and takes long (the interpreter is slow), so it runs only when asked:
//!
//! ```sh
//! TM_IMAGES=<directory with debian-13-genericcloud-amd64.qcow2, -arm64.qcow2 and debian-13-generic-riscv64.qcow2> \
//!   cargo test -p tm-tests --test native -- --ignored --nocapture
//! ```
//!
//! `TM_NATIVE_MACHINES` (default `x86_64-q35,aarch64-virt,riscv64-virt`: machine kinds) and `TM_NATIVE_ENGINES` (default `translate,interp`) choose the runs;
//! `TM_NATIVE_CPUS` (default 2) sets the processors, `TM_NATIVE_TIMEOUT` (seconds, default 7200) bounds each. Each run boots a copy of the image, made in
//! `target/native/` (its console and the tool's stderr stay there).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PASSWORD: &str = "tidemark-test-1";
/// What the guest is asked, between markers.
const QUESTIONS: &str = "echo BEGIN-CHECK; uname -m; cloud-init status; nproc; \
     python3 -c 'import hashlib; print(hashlib.sha256(b\"tidemark\").hexdigest())'; echo END-CHECK";

/// The machine's processors (`TM_NATIVE_CPUS`, default 2).
fn cpus() -> usize {
    std::env::var("TM_NATIVE_CPUS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2)
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// What a machine kind runs: its instruction set's name for itself (uname -m), the image's name, the firmware.
fn machine(kind: &str) -> (&'static str, &'static str, PathBuf, PathBuf) {
    // (where `cargo xtask firmware` puts each machine kind's firmware)
    let fw = root().join("target/modules").join(kind).join("firmware");
    let (code, vars) = (fw.join("code.fd"), fw.join("vars.fd"));
    match kind {
        "x86_64-q35" => ("x86_64", "debian-13-genericcloud-amd64.qcow2", code, vars),
        "aarch64-virt" => ("aarch64", "debian-13-genericcloud-arm64.qcow2", code, vars),
        // (Debian makes no genericcloud image for riscv64: the generic one, with cloud-init too)
        "riscv64-virt" => ("riscv64", "debian-13-generic-riscv64.qcow2", code, vars),
        _ => panic!("no machine kind {kind}"),
    }
}

/// The machine's disk: the cloud image grown to this, as the web UI's default.
const DISK_BYTES: u64 = 8 << 30;

/// Import a cloud image into a new disk of `size` bytes, as the web UI does (`crates/system/wasm/src/image.rs`): the
/// image's clusters read by `qcow2::Source` (whatever compression it uses), written into a qcow2 of our own, which
/// is then grown.
fn import(from: &Path, to: &Path, size: u64) {
    use tm_devices::qcow2::{Qcow2, Source};
    let mut src =
        Source::open(std::fs::File::open(from).expect("the image")).expect("a qcow2 image");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .expect("the disk");
    let bytes = src.size().div_ceil(512) * 512;
    let mut disk = Qcow2::create(file, bytes).expect("a new disk");
    let cs = src.cluster_size();
    let mut buf = vec![0u8; cs as usize];
    for c in 0..src.size().div_ceil(cs) {
        if src.read_cluster(c, &mut buf).expect("reading the image") {
            let n = cs.min(src.size() - c * cs) as usize;
            if buf[..n].iter().any(|&b| b != 0) {
                disk.write(c * cs, &buf[..n]).expect("writing the disk");
            }
        }
    }
    disk.grow(size.max(bytes)).expect("growing the disk");
    disk.flush().expect("the disk");
}

/// The serial console of a running tm-run: what it wrote (escape sequences taken out), and its input.
struct Console {
    child: Child,
    out: Arc<Mutex<String>>,
}

impl Console {
    /// Wait until `what` appears after byte `from` of the output; where it ends.
    fn wait(&self, what: &str, from: usize, timeout: Duration) -> Option<usize> {
        let t = Instant::now();
        while t.elapsed() < timeout {
            {
                let out = self.out.lock().unwrap();
                if let Some(at) = out.get(from..).and_then(|s| s.find(what)) {
                    return Some(from + at + what.len());
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }
    fn send(&mut self, line: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }
    fn len(&self) -> usize {
        self.out.lock().unwrap().len()
    }
}

/// Text without terminal escape sequences and carriage returns: CSI (ESC [ ... final byte), and the strings of OSC,
/// DCS, SOS, PM and APC (ESC ], P, X, ^, _ ... up to ESC \ or BEL), which Ubuntu's systemd writes around commands (its
/// terminal context, OSC 3008) and its terminal queries.
fn plain(bytes: &[u8]) -> String {
    let mut s = String::new();
    // 0 text, 1 after ESC, 2 in CSI, 3 in a string, 4 ESC in a string
    let mut esc = 0;
    for &b in bytes {
        match (esc, b) {
            (0, 0x1b) => esc = 1,
            (1, b'[') => esc = 2,
            (1, b']' | b'P' | b'X' | b'^' | b'_') => esc = 3,
            (1, _) => esc = 0,
            (2, 0x40..=0x7e) => esc = 0,
            (2, _) => {}
            (3, 0x07) => esc = 0,
            (3, 0x1b) => esc = 4,
            (3, _) => {}
            (4, b'\\') => esc = 0,
            (4, _) => esc = 3,
            (_, b'\r') => {}
            _ => s.push(b as char),
        }
    }
    s
}

/// One run of the kind's Debian image: boot, log in, ask, power off. The answers, and how long the login prompt took.
fn run(kind: &str, engine: &str, images: &Path, timeout: Duration) -> (Vec<String>, Duration) {
    let (_, image, ..) = machine(kind);
    run_image(kind, engine, &images.join(image), "debian", None, timeout)
}

/// One run of the cloud image `image`, whose user is `user`, on the CPU model `cpu` (none: the kind's default).
fn run_image(
    kind: &str,
    engine: &str,
    image: &Path,
    user: &str,
    cpu: Option<&str>,
    timeout: Duration,
) -> (Vec<String>, Duration) {
    let (_, _, code, vars) = machine(kind);
    // (under target/, not the system's temporary directory: each run copies a disk image)
    let dir = root().join(format!(
        "target/native/{kind}-{engine}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let disk = dir.join("disk.qcow2");
    let store = dir.join("vars.fd");
    import(image, &disk, DISK_BYTES);
    std::fs::copy(&vars, &store).expect("the variable store");
    let tool = root().join("target/release/tm-run");
    assert!(
        tool.exists(),
        "build tm-run first: cargo build --release -p tm-run"
    );
    let mut child = Command::new(tool)
        .args(["--machine", kind, "--engine", engine])
        .args(cpu.iter().flat_map(|c| ["--cpu", c]))
        .arg("--firmware")
        .arg(&code)
        .arg("--vars")
        .arg(&store)
        .arg("--disk")
        .arg(&disk)
        .arg("--seed")
        .arg(root().join("tests/fixtures/cloud-init"))
        .args([
            "--nic",
            "--mem",
            "2000",
            "--cpus",
            &cpus().to_string(),
            "--seconds",
        ])
        .arg(timeout.as_secs().to_string())
        // (Cranelift's fastest compilation: with its default, an x86 boot's start is slow enough that systemd's
        // 90-second wait for the EFI partition runs out before udevd starts, and the guest drops to emergency mode)
        .env(
            "TM_WASM_OPT",
            std::env::var("TM_WASM_OPT").unwrap_or_else(|_| "none".into()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(dir.join("stderr")).unwrap())
        .spawn()
        .expect("tm-run");
    let out = Arc::new(Mutex::new(String::new()));
    {
        let (mut stdout, out) = (child.stdout.take().unwrap(), out.clone());
        let log = dir.join("console");
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let mut b = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut b) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&b[..n]);
                let _ = std::fs::write(&log, &raw);
                *out.lock().unwrap() = plain(&raw);
            }
        });
    }
    let mut c = Console { child, out };
    let t = Instant::now();
    let at = c.wait("tmnative login:", 0, timeout).unwrap_or_else(|| {
        panic!(
            "{kind} {engine}: no login prompt (console in {})",
            dir.display()
        )
    });
    let to_login = t.elapsed();
    // (cloud-init may still write after the prompt: log in once the console is quiet, asking again if need be)
    let mut from = at;
    let mut logged_in = false;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_secs(15));
        c.send("");
        let Some(p) = c.wait("tmnative login:", from, Duration::from_secs(60)) else {
            continue;
        };
        c.send(user);
        let Some(p) = c.wait("Password:", p, Duration::from_secs(60)) else {
            from = c.len();
            continue;
        };
        c.send(PASSWORD);
        if let Some(p) = c.wait("$ ", p, Duration::from_secs(120)) {
            from = p;
            logged_in = true;
            break;
        }
        from = c.len();
    }
    assert!(
        logged_in,
        "{kind} {engine}: could not log in (console in {})",
        dir.display()
    );
    c.send(QUESTIONS);
    let end = c
        .wait("\nEND-CHECK", from, Duration::from_secs(600))
        .unwrap_or_else(|| panic!("{kind} {engine}: no answers (console in {})", dir.display()));
    let answers: Vec<String> = {
        let out = c.out.lock().unwrap();
        let text = &out[from..end];
        let begin =
            text.rfind("\nBEGIN-CHECK").expect("the answers' start") + "\nBEGIN-CHECK".len();
        text[begin..text.len() - "\nEND-CHECK".len()]
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };
    c.send("sudo poweroff");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(300) {
        if c.child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let _ = c.child.kill();
    let _ = c.child.wait();
    let _ = std::fs::remove_file(&disk);
    eprintln!(
        "{kind} {engine}: login prompt after {:.0} s; {answers:?}",
        to_login.as_secs_f64()
    );
    (answers, to_login)
}

#[test]
#[ignore = "needs the cloud images (TM_IMAGES) and takes long"]
fn every_engine_answers_alike() {
    let images =
        PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"));
    let list = |name: &str, default: &str| -> Vec<String> {
        std::env::var(name)
            .unwrap_or_else(|_| default.into())
            .split(',')
            .map(|s| s.trim().to_string())
            .collect()
    };
    let timeout = Duration::from_secs(
        std::env::var("TM_NATIVE_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(7200),
    );
    let sha = "eebe38051480245b7da6d408af6748766362eedb5c0478ca15d8c477cc3f0b56";
    for kind in list("TM_NATIVE_MACHINES", "x86_64-q35,aarch64-virt,riscv64-virt") {
        let (uname, ..) = machine(&kind);
        for engine in list("TM_NATIVE_ENGINES", "translate,interp") {
            let (answers, _) = run(&kind, &engine, &images, timeout);
            assert_eq!(
                answers,
                [uname, "status: done", &cpus().to_string(), sha],
                "{kind} {engine}: the guest's answers"
            );
        }
    }
}

/// Ubuntu 26.04's riscv64 cloud image (ubuntu-26.04-server-cloudimg-riscv64.img in `TM_IMAGES`), unchanged, on
/// riscv64-virt with the RVA23 CPU model (Ubuntu's riscv64 programs are built for RVA23: the vector unit is needed):
/// through UEFI, its login prompt, the same answers as Debian's.
#[test]
#[ignore = "needs Ubuntu's riscv64 cloud image (TM_IMAGES) and takes long"]
fn ubuntu_runs_on_rva23() {
    let images =
        PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"));
    let timeout = Duration::from_secs(
        std::env::var("TM_NATIVE_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(7200),
    );
    let image = images.join("ubuntu-26.04-server-cloudimg-riscv64.img");
    let (answers, _) = run_image(
        "riscv64-virt",
        "translate",
        &image,
        "ubuntu",
        Some("RVA23"),
        timeout,
    );
    assert_eq!(
        answers,
        [
            "riscv64",
            "status: done",
            &cpus().to_string(),
            "eebe38051480245b7da6d408af6748766362eedb5c0478ca15d8c477cc3f0b56"
        ],
        "Ubuntu on RVA23: the guest's answers"
    );
}

/// Vector code on riscv64-virt with the RVA23 CPU model: tests/fixtures/initramfs/vector-riscv64.c (compiled here with
/// clang for RV64GCV, its loops vectorized) as /init under Debian's kernel, with each engine: the same output as under
/// QEMU's user mode (`qemu-riscv64 -cpu rva23s64`).
#[test]
#[ignore = "needs Debian's riscv64 kernel (TM_IMAGES) and clang with lld (`nix develop`)"]
fn vector_code_agrees() {
    let images =
        PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"));
    let dir = root().join("target/native/vector-riscv64");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let out = Command::new(cc)
        .args(["--target=riscv64-linux-gnu", "-march=rv64gcv", "-O3"])
        .args(["-ffreestanding", "-fno-stack-protector", "-fno-builtin"])
        .args(["-nostdlib", "-static", "-fuse-ld=lld"])
        .args(["-Wl,-e,_start", "-o"])
        .arg(&init)
        .arg(root().join("tests/fixtures/initramfs/vector-riscv64.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "vector-riscv64.c: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let initrd = dir.join("initramfs.cpio");
    let program = std::fs::read(&init).unwrap();
    std::fs::write(
        &initrd,
        tm_tests::cpio(&[("dev", 0o040755, &[]), ("init", 0o100755, &program)]),
    )
    .unwrap();
    for engine in ["translate", "interp"] {
        let lines = initramfs_run(
            "riscv64-virt",
            engine,
            &images,
            &initrd,
            Some("RVA23"),
            Duration::from_secs(600),
        );
        assert_eq!(
            lines,
            ["VECTOR 000001f6b47992a8 4160dcc3160398a3 5f88dbe2ca47d9f3 00000000000000c9"],
            "{engine}: the vector program's output"
        );
    }
}

/// The Debian name of a machine kind's instruction set (busybox-static's, the kernel's), and its serial console.
fn debian(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "x86_64-q35" => ("amd64", "ttyS0"),
        "aarch64-virt" => ("arm64", "ttyAMA0"),
        "riscv64-virt" => ("riscv64", "ttyS0"),
        _ => panic!("no machine kind {kind}"),
    }
}

/// Boot the kernel and the initramfs with an engine; the lines between the markers.
fn initramfs_run(
    kind: &str,
    engine: &str,
    images: &Path,
    initrd: &Path,
    cpu: Option<&str>,
    timeout: Duration,
) -> Vec<String> {
    let (deb, console) = debian(kind);
    // ("translate@N": the translating engine letting a module go once it went unused for N ms; "translate#N", or
    // "translate@N#M": giving back the slots no unit needs once more than N, or M, are taken)
    let (engine, returns) = match engine.split_once('#') {
        Some((e, n)) => (e, Some(n)),
        None => (engine, None),
    };
    let (engine, idle) = match engine.split_once('@') {
        Some((e, ms)) => (e, Some(ms)),
        None => (engine, None),
    };
    let mut run = Command::new(root().join("target/release/tm-run"));
    if let Some(ms) = idle {
        run.args(["--idle-after", ms]);
    }
    if let Some(n) = returns {
        run.args(["--return-above", n]);
    }
    let out = run
        .args(["--machine", kind, "--engine", engine])
        .args(cpu.iter().flat_map(|c| ["--cpu", c]))
        .arg("--kernel")
        .arg(images.join(format!("linux-{deb}")))
        .arg("--initrd")
        .arg(initrd)
        .args(["--append", &format!("console={console} quiet")])
        .args(["--mem", "512", "--cpus", "2", "--seconds"])
        .arg(timeout.as_secs().to_string())
        .env(
            "TM_WASM_OPT",
            std::env::var("TM_WASM_OPT").unwrap_or_else(|_| "none".into()),
        )
        .stdin(Stdio::null())
        .output()
        .expect("tm-run");
    let text = plain(&out.stdout);
    let begin = text.find("BEGIN-CHECK\n").unwrap_or_else(|| {
        panic!(
            "{kind} {engine}: no output from /init:\n{}\n{}",
            &text[text.len().saturating_sub(2000)..],
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let end = text.find("\nEND-CHECK").expect("the end of the output");
    if let Some(ms) = idle {
        // (each processor's report: "...; N units dropped as idle; ...")
        let report = String::from_utf8_lossy(&out.stderr);
        let idled: u64 = report
            .split("; ")
            .filter_map(|p| p.strip_suffix(" units dropped as idle"))
            .filter_map(|n| n.parse::<u64>().ok())
            .sum();
        assert!(
            idled > 0,
            "{kind} {engine}@{ms}: no unit was dropped as idle:\n{report}"
        );
        eprintln!("{kind} {engine}@{ms}: {idled} units dropped as idle");
    }
    text[begin + "BEGIN-CHECK\n".len()..end]
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
#[ignore = "needs the kernels and busybox (TM_IMAGES), and the interpreter is slow"]
fn interp_and_translation_agree() {
    let images =
        PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"));
    let list = |name: &str, default: &str| -> Vec<String> {
        std::env::var(name)
            .unwrap_or_else(|_| default.into())
            .split(',')
            .map(|s| s.trim().to_string())
            .collect()
    };
    let timeout = Duration::from_secs(
        std::env::var("TM_NATIVE_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(7200),
    );
    let init = std::fs::read(root().join("tests/fixtures/initramfs/init")).unwrap();
    for kind in list("TM_NATIVE_MACHINES", "x86_64-q35,aarch64-virt,riscv64-virt") {
        let (uname, ..) = machine(&kind);
        let (deb, _) = debian(&kind);
        let busybox = std::fs::read(images.join(format!("busybox-{deb}"))).expect("busybox");
        let dir = root().join(format!("target/native/initramfs-{uname}"));
        std::fs::create_dir_all(&dir).unwrap();
        let initrd = dir.join("initramfs.cpio");
        std::fs::write(
            &initrd,
            tm_tests::cpio(&[
                ("bin", 0o040755, &[]),
                ("dev", 0o040755, &[]),
                ("init", 0o100755, &init),
                ("bin/busybox", 0o100755, &busybox),
            ]),
        )
        .unwrap();
        let mut seen: Vec<(String, Vec<String>)> = Vec::new();
        for engine in list("TM_NATIVE_ENGINES", "translate,interp") {
            let t = Instant::now();
            let lines = initramfs_run(&kind, &engine, &images, &initrd, None, timeout);
            eprintln!(
                "{kind} {engine}: {:.0} s; {lines:?}",
                t.elapsed().as_secs_f64()
            );
            assert_eq!(
                lines,
                [
                    uname,
                    "2",
                    "bbd1b21f3e715f3258bf27a7a25b68c7e63dceac1d91338fa33d4ffe2a18007a  -",
                    "f6351f5ead9a700e34275480b3856ea738122a7c57bdeb744a631251c069587a  -",
                    "bb9f8df61474d25e71fa00722318cd387396ca1736605e1248821cc0de3d3af8  -",
                    "333338333350000",
                    "8.178368103610",
                    "1.414213562373 2.718281828459",
                    "2037076108",
                    "417159104",
                ],
                "{kind} {engine}: the output of /init"
            );
            seen.push((engine, lines));
        }
        for w in seen.windows(2) {
            assert_eq!(w[0].1, w[1].1, "{kind}: {} and {} differ", w[0].0, w[1].0);
        }
    }
}
