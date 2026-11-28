//! The Linux kernel for wasm (the program product's: third_party/linux), booted in Node.js by packages/user (through
//! tests/user/boot.mjs) on one CPU. It needs the kernels built (`cargo xtask linux x86_64`, into
//! target/third_party/linux/x86_64/): as for a machine, a guest's memory of at most 4 GiB is a 32-bit memory with
//! vmlinux.wasm, a larger one a 64-bit memory with vmlinux-64.wasm. Every boot runs on both: an address out of the
//! memory traps on the 64-bit kernel, where the 32-bit one would wrap it.
//!
//! The first process is tests/user/init.c, a static x86-64 program, in an initramfs the test writes.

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

/// A cpio archive (newc) of `files` (name, mode, contents), as the kernel unpacks an initramfs.
fn cpio(files: &[(&str, u32, &[u8])]) -> Vec<u8> {
    fn pad(out: &mut Vec<u8>) {
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let mut out = Vec::new();
    let mut entry = |ino: u32, name: &str, mode: u32, data: &[u8]| {
        let fields = [
            ino,
            mode,
            0,
            0,
            1,
            0,
            data.len() as u32,
            0,
            0,
            0,
            0,
            name.len() as u32 + 1,
            0,
        ];
        out.extend_from_slice(b"070701");
        for f in fields {
            out.extend_from_slice(format!("{f:08x}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        pad(&mut out);
        out.extend_from_slice(data);
        pad(&mut out);
    };
    for (k, (name, mode, data)) in files.iter().enumerate() {
        entry(k as u32 + 1, name, *mode, data);
    }
    entry(0, "TRAILER!!!", 0, &[]);
    out
}

/// The initramfs with tests/user/init.c as /init (built for x86-64 with the clang on PATH), and its entry point.
fn initramfs() -> (PathBuf, u64) {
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
    let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
    let image = dir.join("initramfs.cpio");
    std::fs::write(&image, cpio(&[("init", 0o100755, &elf)])).unwrap();
    (image, entry)
}

/// Boot a machine of `mib` MiB: its console, and how long it ran.
fn boot(mib: u32, initramfs: &Path, command_line: &str) -> (String, Duration) {
    let t = Instant::now();
    let out = Command::new("node")
        .arg(root().join("tests/user/boot.mjs"))
        .arg(kernels())
        .arg(mib.to_string())
        .arg(initramfs)
        .arg(command_line)
        .output()
        .expect("run node (`nix develop` has it)");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        t.elapsed(),
    )
}

fn has(console: &str, what: &str) {
    assert!(
        console.contains(what),
        "{what:?} is not in the console:\n{console}"
    );
}

/// A machine of `mib` MiB, whose guest's memory is `width` bits wide, ends its Linux lines at `top` and has `pages`
/// pages, goes from the kernel's start to the first process, which enters user mode at its entry.
fn boots_to_user_mode(mib: u32, width: u32, top: &str, pages: &str) {
    let (image, entry) = initramfs();
    let (console, _) = boot(mib, &image, "keep_bootcon");
    has(
        &console,
        &format!("[host] a {width}-bit memory of {mib} MiB"),
    );
    // the release, who built it and when do not depend on the machine that built it
    has(
        &console,
        "Linux version 7.3.6 (tidemark@tidemark) (clang version 21.1.8, LLD 21.1.8) #1 ",
    );
    has(&console, "printk: legacy bootconsole [wasmboot0] enabled");
    // all of the guest's memory, at its physical addresses
    has(
        &console,
        &format!("  Normal   [mem 0x0000000000000000-{top}]"),
    );
    has(
        &console,
        &format!("Built 1 zonelists, mobility grouping on.  Total pages: {pages}"),
    );
    // the page's clock, then the kernel's threads (rest_init's first task switch), the initcalls, the initramfs
    has(&console, "clocksource: Switched to clocksource wasm");
    has(&console, "Unpacking initramfs...");
    has(&console, "Run /init as init process");
    // the program loaded (exec), on its stack, at its entry: user mode, which the engine will run
    has(
        &console,
        &format!("[host] the machine stopped: user mode: rip={entry:#x} rsp=0x7fff"),
    );
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_to_user_mode_in_a_32_bit_memory() {
    boots_to_user_mode(256, 32, "0x000000000fffffff", "65536");
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_to_user_mode_in_all_of_a_32_bit_memory() {
    boots_to_user_mode(4096, 32, "0x00000000ffffffff", "1048576");
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_to_user_mode_in_a_64_bit_memory_past_4_gib() {
    boots_to_user_mode(4608, 64, "0x000000011fffffff", "1179648");
}

/// A second's sleep in the kernel (rootdelay): the timer's interrupt and the idle CPU's waking. With no /init and no
/// root device the kernel then panics, and restarts (panic=-1), which stops the machine.
fn sleeps_a_second(mib: u32) {
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-empty.cpio");
    std::fs::write(&empty, cpio(&[])).unwrap();
    let (console, took) = boot(mib, &empty, "keep_bootcon rootdelay=1 panic=-1");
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
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn sleeps_a_second_in_a_32_bit_memory() {
    sleeps_a_second(256);
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn sleeps_a_second_in_a_64_bit_memory() {
    sleeps_a_second(4608);
}

/// The same in a browser (tests/user/browser/run.mjs: a cross-origin isolated page, Web Workers): `browser` is
/// "chromium" (`nix develop` has it; TM_CHROMIUM names another) or "firefox" (TM_FIREFOX names it).
fn in_a_browser(browser: &str, mib: u32, initramfs: &Path, command_line: &str) -> String {
    let out = Command::new("node")
        .arg(root().join("tests/user/browser/run.mjs"))
        .arg(kernels())
        .arg(initramfs)
        .arg(mib.to_string())
        .arg(command_line)
        .env("TM_BROWSER", browser)
        .output()
        .expect("run node (`nix develop` has it)");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn boots_to_user_mode_in(browser: &str) {
    let (image, entry) = initramfs();
    for (mib, width) in [(256, 32), (4608, 64)] {
        let console = in_a_browser(browser, mib, &image, "keep_bootcon");
        has(&console, &format!("a {width}-bit memory of {mib} MiB"));
        has(&console, "Run /init as init process");
        has(
            &console,
            &format!("[host] the machine stopped: user mode: rip={entry:#x} rsp=0x7fff"),
        );
    }
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-empty.cpio");
    std::fs::write(&empty, cpio(&[])).unwrap();
    let console = in_a_browser(browser, 256, &empty, "keep_bootcon rootdelay=1 panic=-1");
    has(&console, "Waiting 1 sec before mounting root device...");
    has(&console, "[host] the machine stopped: the kernel restarted");
}

#[test]
#[ignore = "needs the kernels built (cargo xtask linux x86_64) and Chromium"]
fn boots_to_user_mode_in_chromium() {
    boots_to_user_mode_in("chromium");
}

#[test]
#[ignore = "needs the kernels built (cargo xtask linux x86_64) and Firefox"]
fn boots_to_user_mode_in_firefox() {
    boots_to_user_mode_in("firefox");
}
