//! The program product (packages/user): the Linux kernel for wasm (third_party/linux) on one CPU, which runs the user
//! programs on the engine, booted in Node.js (tests/user/boot.mjs) and in browsers (tests/user/browser). It needs the
//! kernels (`cargo xtask linux x86_64`, into target/third_party/linux/x86_64/) and the engine's modules (`cargo xtask
//! wasm engine`, into packages/webui/public/engine/x86_64/): as for a machine, a guest's memory of at most 4 GiB is a
//! 32-bit memory with vmlinux.wasm and engine.wasm, a larger one a 64-bit memory with vmlinux-64.wasm and
//! engine-64.wasm. The last page of each processor's is the place the kernel and the engine share.
//!
//! The first process is tests/user/init.c, a static x86-64 program, in an initramfs the test writes with /dev/console.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn kernels() -> PathBuf {
    let dir = root().join("target/third_party/linux/x86_64");
    assert!(
        dir.join("vmlinux.wasm").exists() && dir.join("vmlinux-64.wasm").exists(),
        "{}: build the kernels with `cargo xtask linux x86_64`",
        dir.display()
    );
    dir
}

fn engines() -> PathBuf {
    let dir = root().join("packages/webui/public/engine/x86_64");
    assert!(
        dir.join("engine.wasm").exists() && dir.join("engine-64.wasm").exists(),
        "{}: build the engine's modules with `cargo xtask wasm engine`",
        dir.display()
    );
    dir
}

/// A file of a cpio archive: its name, mode, contents, and the device it is (major, minor) for a device's node.
struct Entry<'a>(&'a str, u32, &'a [u8], (u32, u32));

/// A cpio archive (newc) of `files`, as the kernel unpacks an initramfs.
fn cpio(files: &[Entry]) -> Vec<u8> {
    fn pad(out: &mut Vec<u8>) {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    let mut out = Vec::new();
    let mut entry = |ino: u32, e: &Entry| {
        let Entry(name, mode, data, (major, minor)) = *e;
        let fields = [ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, major, minor];
        out.extend_from_slice(b"070701");
        for f in fields.iter().chain(&[name.len() as u32 + 1, 0]) {
            out.extend_from_slice(format!("{f:08x}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        pad(&mut out);
        out.extend_from_slice(data);
        pad(&mut out);
    };
    for (k, e) in files.iter().enumerate() {
        entry(k as u32 + 1, e);
    }
    entry(0, &Entry("TRAILER!!!", 0, &[], (0, 0)));
    out
}

/// The initramfs: /dev/console (the console the kernel gives init) and tests/user/init.c as /init (built for x86-64
/// with the clang on PATH).
fn initramfs() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
    // the unwrapped clang `nix develop` names (Nix's wrapper is for the host's programs), with ld.lld
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let out = Command::new(cc)
        .args([
            "--target=x86_64-linux-gnu",
            "-O2",
            "-ffreestanding",
            "-fno-stack-protector",
        ])
        .args([
            "-nostdlib",
            "-static",
            "-fuse-ld=lld",
            "-Wl,-e,_start",
            "-o",
        ])
        .arg(&init)
        .arg(root().join("tests/user/init.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "init.c: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let elf = std::fs::read(&init).unwrap();
    let image = dir.join("initramfs.cpio");
    let files = [
        Entry("dev", 0o040755, &[], (0, 0)),
        Entry("dev/console", 0o020600, &[], (5, 1)),
        Entry("init", 0o100755, &elf, (0, 0)),
    ];
    std::fs::write(&image, cpio(&files)).unwrap();
    image
}

/// An initramfs with nothing in it.
fn empty() -> PathBuf {
    let image = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-empty.cpio");
    std::fs::write(&image, cpio(&[])).unwrap();
    image
}

fn devices() -> PathBuf {
    let dir = root().join("packages/webui/public/user");
    assert!(
        dir.join("devices.wasm").exists() && dir.join("devices-64.wasm").exists(),
        "{}: build the devices' modules with `cargo xtask wasm user`",
        dir.display()
    );
    dir
}

/// Boot a machine in Node.js (tests/user/boot.mjs) as `machine` describes it, with the kernels and the modules: its
/// console, and how long it ran.
fn boot_machine(mut machine: serde_json::Value) -> (String, Duration) {
    machine["kernels"] = kernels().display().to_string().into();
    machine["engines"] = engines().display().to_string().into();
    machine["devices"] = devices().display().to_string().into();
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "machine-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&file, machine.to_string()).unwrap();
    let t = Instant::now();
    let out = Command::new("node")
        .arg("--import")
        .arg(root().join("tests/user/ts-loader.mjs"))
        .arg(root().join("tests/user/boot.mjs"))
        .arg(&file)
        .output()
        .expect("run node (`nix develop` has it)");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        t.elapsed(),
    )
}

/// Boot a machine of `mib` MiB from an initramfs in Node.js: its console, and how long it ran.
fn boot(mib: u32, initramfs: &Path, command_line: &str) -> (String, Duration) {
    boot_machine(serde_json::json!({
        "mib": mib,
        "initramfs": initramfs.display().to_string(),
        "commandLine": command_line,
    }))
}

fn has(console: &str, what: &str) {
    assert!(
        console.contains(what),
        "{what:?} is not in the console:\n{console}"
    );
}

/// What a machine's console says from the kernel's start to its first program's end: the program's line, and how it
/// ended (exit 42: the kernel stops, init having ended).
fn runs_the_first_program(console: &str) {
    // the release, who built it and when do not depend on the machine that built it
    has(
        console,
        "Linux version 7.3.6 (tidemark@tidemark) (clang version 21.1.8, LLD 21.1.8) #1 ",
    );
    has(console, "printk: legacy console [hvc0] enabled");
    // the page's clock, then the kernel's threads (rest_init's first task switch), the initcalls, the initramfs
    has(console, "clocksource: Switched to clocksource wasm");
    has(console, "Trying to unpack rootfs image as initramfs...");
    has(console, "Run /init as init process");
    // the program on the engine: write(1, ...) on the console (a terminal, which ends its lines with CR LF), then
    // exit(42)
    has(console, "\nhello from x86-64 user mode\r\n");
    has(
        console,
        "Kernel panic - not syncing: Attempted to kill init! exitcode=0x00002a00",
    );
    has(console, "[host] the machine stopped: the kernel restarted");
}

/// A machine of `mib` MiB, whose guest's memory is `width` bits wide, whose RAM ends at `top` and has `pages` pages.
fn boots_and_runs(mib: u32, width: u32, top: &str, pages: &str) {
    let (console, _) = boot(mib, &initramfs(), "console=hvc0 panic=-1");
    has(
        &console,
        &format!("[host] a {width}-bit memory of {mib} MiB"),
    );
    // all of the guest's RAM, at its physical addresses (the shared place after it is not the kernel's)
    has(
        &console,
        &format!("  Normal   [mem 0x0000000000000000-{top}]"),
    );
    has(
        &console,
        &format!("Built 1 zonelists, mobility grouping on.  Total pages: {pages}"),
    );
    runs_the_first_program(&console);
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm engine"]
fn runs_a_program_in_a_32_bit_memory() {
    boots_and_runs(256, 32, "0x000000000fffefff", "65535");
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm engine"]
fn runs_a_program_in_all_of_a_32_bit_memory() {
    boots_and_runs(4096, 32, "0x00000000ffffefff", "1048575");
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm engine"]
fn runs_a_program_in_a_64_bit_memory_past_4_gib() {
    boots_and_runs(4608, 64, "0x000000011fffefff", "1179647");
}

/// A second's sleep in the kernel (rootdelay): the timer's interrupt and the idle CPU's waking. With no /init and no
/// root device the kernel then panics, and restarts (panic=-1), which stops the machine.
fn sleeps_a_second(mib: u32) {
    let (console, took) = boot(mib, &empty(), "console=hvc0 rootdelay=1 panic=-1");
    has(&console, "Waiting 1 sec before mounting root device...");
    has(
        &console,
        "Kernel panic - not syncing: VFS: Unable to mount root fs",
    );
    has(&console, "[host] the machine stopped: the kernel restarted");
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(10),
        "{took:?}"
    );
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm engine"]
fn sleeps_a_second_in_a_32_bit_memory() {
    sleeps_a_second(256);
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm engine"]
fn sleeps_a_second_in_a_64_bit_memory() {
    sleeps_a_second(4608);
}

/// The same in a browser (tests/user/browser/run.mjs: a cross-origin isolated page, Web Workers): `browser` is
/// "chromium" (`nix develop` has it; TM_CHROMIUM names another) or "firefox" (TM_FIREFOX names it).
fn in_a_browser(browser: &str, mib: u32, initramfs: &Path, command_line: &str) -> String {
    let out = Command::new("node")
        .arg(root().join("tests/user/browser/run.mjs"))
        .arg(kernels())
        .arg(engines())
        .arg(devices())
        .arg(initramfs)
        .arg(mib.to_string())
        .arg(command_line)
        .env("TM_BROWSER", browser)
        .output()
        .expect("run node (`nix develop` has it)");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn runs_a_program_in(browser: &str) {
    let image = initramfs();
    for (mib, width) in [(256, 32), (4608, 64)] {
        let console = in_a_browser(browser, mib, &image, "console=hvc0 panic=-1");
        has(&console, &format!("a {width}-bit memory of {mib} MiB"));
        runs_the_first_program(&console);
    }
    let console = in_a_browser(browser, 256, &empty(), "console=hvc0 rootdelay=1 panic=-1");
    has(&console, "Waiting 1 sec before mounting root device...");
    has(&console, "[host] the machine stopped: the kernel restarted");
}

#[test]
#[ignore = "needs the kernels and the engine built (cargo xtask linux x86_64, cargo xtask wasm engine) and Chromium"]
fn runs_a_program_in_chromium() {
    runs_a_program_in("chromium");
}

#[test]
#[ignore = "needs the kernels and the engine built (cargo xtask linux x86_64, cargo xtask wasm engine) and Firefox"]
fn runs_a_program_in_firefox() {
    runs_a_program_in("firefox");
}
