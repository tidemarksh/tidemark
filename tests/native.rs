//! Booting a machine natively, the same way for every instruction set.
//!
//! `interp_and_fn_agree`: a kernel and a small initramfs (tests/fixtures/initramfs/init, run by Debian's static
//! busybox, `busybox-<arch>` in `TM_IMAGES`, with the kernel `linux-<arch>`) started directly with each engine, two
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
//! TM_IMAGES=<directory with debian-13-genericcloud-amd64.qcow2 and -arm64.qcow2> \
//!   cargo test -p tm-tests --test native -- --ignored --nocapture
//! ```
//!
//! `TM_NATIVE_ARCHES` (default `x86_64,arm64`) and `TM_NATIVE_ENGINES` (default `fn,interp`) choose the runs;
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

/// The machine as each instruction set has it: its name for itself (uname -m), the image's name, the firmware.
fn machine(arch: &str) -> (&'static str, &'static str, PathBuf, PathBuf) {
    let fw = root().join("packages/webui/public/firmware");
    match arch {
        "x86_64" => (
            "x86_64",
            "debian-13-genericcloud-amd64.qcow2",
            fw.join("OVMF_CODE.fd"),
            fw.join("OVMF_VARS.fd"),
        ),
        "arm64" => (
            "aarch64",
            "debian-13-genericcloud-arm64.qcow2",
            fw.join("arm64/QEMU_EFI.fd"),
            fw.join("arm64/QEMU_VARS.fd"),
        ),
        _ => panic!("no machine for {arch}"),
    }
}

/// The machine's disk: the cloud image grown to this, as the web UI's default.
const DISK_BYTES: u64 = 8 << 30;

/// Import a cloud image into a new disk of `size` bytes, as the web UI does (`crates/wasm/src/image.rs`): the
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

/// Text without terminal escape sequences (ESC [ ... final byte) and carriage returns.
fn plain(bytes: &[u8]) -> String {
    let mut s = String::new();
    let mut esc = 0;
    for &b in bytes {
        match (esc, b) {
            (0, 0x1b) => esc = 1,
            (1, b'[') => esc = 2,
            (1, _) => esc = 0,
            (2, 0x40..=0x7e) => esc = 0,
            (2, _) => {}
            (_, b'\r') => {}
            _ => s.push(b as char),
        }
    }
    s
}

/// One run: boot, log in, ask, power off. The answers, and how long the login prompt took.
fn run(arch: &str, engine: &str, images: &Path, timeout: Duration) -> (Vec<String>, Duration) {
    let (_, image, code, vars) = machine(arch);
    // (under target/, not the system's temporary directory: each run copies a disk image)
    let dir = root().join(format!(
        "target/native/{arch}-{engine}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let disk = dir.join("disk.qcow2");
    let store = dir.join("vars.fd");
    import(&images.join(image), &disk, DISK_BYTES);
    std::fs::copy(&vars, &store).expect("the variable store");
    let tool = root().join("target/release/tm-run");
    assert!(
        tool.exists(),
        "build tm-run first: cargo build --release -p tm-run"
    );
    let mut child = Command::new(tool)
        .args(["--arch", arch, "--engine", engine])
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
            "{arch} {engine}: no login prompt (console in {})",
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
        c.send("debian");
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
        "{arch} {engine}: could not log in (console in {})",
        dir.display()
    );
    c.send(QUESTIONS);
    let end = c
        .wait("\nEND-CHECK", from, Duration::from_secs(600))
        .unwrap_or_else(|| panic!("{arch} {engine}: no answers (console in {})", dir.display()));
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
        "{arch} {engine}: login prompt after {:.0} s; {answers:?}",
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
    for arch in list("TM_NATIVE_ARCHES", "x86_64,arm64") {
        let (uname, ..) = machine(&arch);
        for engine in list("TM_NATIVE_ENGINES", "fn,interp") {
            let (answers, _) = run(&arch, &engine, &images, timeout);
            assert_eq!(
                answers,
                [uname, "status: done", &cpus().to_string(), sha],
                "{arch} {engine}: the guest's answers"
            );
        }
    }
}

/// The Debian name of an instruction set (busybox-static's, the kernel's), and its serial console.
fn debian(arch: &str) -> (&'static str, &'static str) {
    match arch {
        "x86_64" => ("amd64", "ttyS0"),
        "arm64" => ("arm64", "ttyAMA0"),
        _ => panic!("no machine for {arch}"),
    }
}

/// Boot the kernel and the initramfs with an engine; the lines between the markers.
fn initramfs_run(
    arch: &str,
    engine: &str,
    images: &Path,
    initrd: &Path,
    timeout: Duration,
) -> Vec<String> {
    let (deb, console) = debian(arch);
    let out = Command::new(root().join("target/release/tm-run"))
        .args(["--arch", arch, "--engine", engine])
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
            "{arch} {engine}: no output from /init:\n{}\n{}",
            &text[text.len().saturating_sub(2000)..],
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let end = text.find("\nEND-CHECK").expect("the end of the output");
    text[begin + "BEGIN-CHECK\n".len()..end]
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
#[ignore = "needs the kernels and busybox (TM_IMAGES), and the interpreter is slow"]
fn interp_and_fn_agree() {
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
    for arch in list("TM_NATIVE_ARCHES", "x86_64,arm64") {
        let (uname, ..) = machine(&arch);
        let (deb, _) = debian(&arch);
        let busybox = std::fs::read(images.join(format!("busybox-{deb}"))).expect("busybox");
        let dir = root().join(format!("target/native/initramfs-{arch}"));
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
        for engine in list("TM_NATIVE_ENGINES", "fn,interp") {
            let t = Instant::now();
            let lines = initramfs_run(&arch, &engine, &images, &initrd, timeout);
            eprintln!(
                "{arch} {engine}: {:.0} s; {lines:?}",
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
                "{arch} {engine}: the output of /init"
            );
            seen.push((engine, lines));
        }
        for w in seen.windows(2) {
            assert_eq!(w[0].1, w[1].1, "{arch}: {} and {} differ", w[0].0, w[1].0);
        }
    }
}
