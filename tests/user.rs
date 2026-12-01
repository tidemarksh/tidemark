//! The program product (packages/user): the Linux kernel for wasm (third_party/linux) on one or several CPUs (a worker
//! each), which runs the user programs on the engine (x86-64's, 32-bit x86's, AArch64's, RISC-V's), booted in Node.js
//! (tests/user/boot.mjs) and in browsers (tests/user/browser). It needs the kernels (`cargo xtask linux`, into
//! target/third_party/linux/<isa>/), the engine's and the devices' modules (`cargo xtask wasm user`, into
//! target/modules/): as for a machine, a guest's memory of at most 4 GiB is a 32-bit memory with vmlinux.wasm
//! and engine.wasm, a larger one a 64-bit memory with vmlinux-64.wasm and engine-64.wasm.
//!
//! The small tests' first process is a static program (tests/user/*.c) in an initramfs the test writes with
//! /dev/console; the others boot Debian's own cloud images (TM_WORKLOADS, TM_DEBIAN_ARM64, TM_DEBIAN_RISCV64) with a disk, the
//! cloud-init seed and a network card, through the relay (TM_USER_RELAY).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn kernels() -> PathBuf {
    kernels_of("x86_64")
}

/// The kernels of instruction set `isa` (`cargo xtask linux <isa>`).
fn kernels_of(isa: &str) -> PathBuf {
    let dir = root().join(format!("target/third_party/linux/{isa}"));
    assert!(
        dir.join("vmlinux.wasm").exists() && dir.join("vmlinux-64.wasm").exists(),
        "{}: build the kernels with `cargo xtask linux {isa}`",
        dir.display()
    );
    dir
}

fn engines() -> PathBuf {
    engines_of("x86_64")
}

/// The engine's modules for instruction set `isa`.
fn engines_of(isa: &str) -> PathBuf {
    let dir = root().join(format!("target/modules/engine/{isa}"));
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
    let dir = root().join("target/modules/user");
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
    // (the programs' instruction set: "isa", x86-64's by default)
    let isa = machine["isa"].as_str().unwrap_or("x86_64").to_string();
    machine["kernels"] = kernels_of(&isa).display().to_string().into();
    machine["engines"] = engines_of(&isa).display().to_string().into();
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
        // (the page's log: the test's own, beside the console it returns)
        .stderr(std::process::Stdio::inherit())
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

/// An initramfs with /dev/console and tests/user/smp.c as /init.
fn smp_initramfs() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-smp");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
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
        .arg(root().join("tests/user/smp.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "smp.c: {}",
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

/// An initramfs with /dev/console and tests/user/hello32.c, a static 32-bit x86 program, as /init.
fn ia32_initramfs() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-ia32");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let out = Command::new(cc)
        .args([
            "--target=i386-linux-gnu",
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
        .arg(root().join("tests/user/hello32.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "hello32.c: {}",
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

/// A 32-bit x86 program (IA32_EMULATION) as the first process, on 2 CPUs: its system calls through int 0x80, its TLS
/// in the GDT (set_thread_area, GS loaded with it), a signal on a handler with SA_SIGINFO (its 32-bit frame, its
/// siginfo, the x87's state kept across it), fork and waitpid, fstat64; it exits with 42.
#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm user"]
fn runs_a_32_bit_program() {
    let (console, _) = boot_machine(serde_json::json!({
        "mib": 256,
        "cpus": 2,
        "initramfs": ia32_initramfs().display().to_string(),
        "commandLine": "console=hvc0 panic=-1",
    }));
    has(
        &console,
        "tls 12 32343, signal 10 code 0 fpu kept, child 7, fstat64 0 mode 2\r\n",
    );
    has(&console, "Attempted to kill init! exitcode=0x00002a00");
}

/// An initramfs with /dev/console and tests/user/hello64a.c, a static AArch64 program, as /init.
fn aarch64_initramfs() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-aarch64");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let out = Command::new(cc)
        .args([
            "--target=aarch64-linux-gnu",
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
        .arg(root().join("tests/user/hello64a.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "hello64a.c: {}",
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

/// An AArch64 program as the first process, on 2 CPUs (the kernel and the engine for AArch64): its system calls
/// through SVC, its TLS (TPIDR_EL0), a signal on a handler with SA_SIGINFO and no restorer (it returns through the
/// kernel's [sigpage]) with a V register kept across it, the generic timer's counter, fork and wait4; it exits with 42.
/// The same on 16 CPUs in a 64-bit memory (4608 MiB: vmlinux-64.wasm, engine-64.wasm).
#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux aarch64, cargo xtask wasm user"]
fn runs_an_aarch64_program() {
    for (mib, cpus) in [(256, 2), (4608, 16)] {
        let (console, _) = boot_machine(serde_json::json!({
            "isa": "aarch64",
            "mib": mib,
            "cpus": cpus,
            "initramfs": aarch64_initramfs().display().to_string(),
            "commandLine": "console=hvc0 panic=-1",
        }));
        has(&console, &format!("SMP: {cpus} CPUs online"));
        has(
            &console,
            "tls 32343, signal 10 code 0 fpu kept, counter on, child 7\r\n",
        );
        has(&console, "Attempted to kill init! exitcode=0x00002a00");
    }
}

/// An initramfs with /dev/console and tests/user/hello64r.c, a static RISC-V program, as /init.
fn riscv64_initramfs() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-riscv64");
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init");
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let out = Command::new(cc)
        .args([
            "--target=riscv64-linux-gnu",
            "-march=rv64gc",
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
        .arg(root().join("tests/user/hello64r.c"))
        .output()
        .expect("run clang (`nix develop` has it)");
    assert!(
        out.status.success(),
        "hello64r.c: {}",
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

/// A RISC-V program as the first process, on 2 CPUs (the kernel and the engine for RISC-V): its system calls through
/// ECALL, its TLS (tp), a signal on a handler with SA_SIGINFO (it returns through the kernel's [sigpage]) with a
/// floating-point register kept across it, the time, riscv_hwprobe, fork and wait4; it exits with 42. The same on 16
/// CPUs in a 64-bit memory (4608 MiB: vmlinux-64.wasm, engine-64.wasm).
#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux riscv64, cargo xtask wasm user"]
fn runs_a_riscv64_program() {
    for (mib, cpus) in [(256, 2), (4608, 16)] {
        let (console, _) = boot_machine(serde_json::json!({
            "isa": "riscv64",
            "mib": mib,
            "cpus": cpus,
            "initramfs": riscv64_initramfs().display().to_string(),
            "commandLine": "console=hvc0 panic=-1",
        }));
        has(&console, &format!("SMP: {cpus} CPUs online"));
        has(
            &console,
            "tls 32343, signal 10 code 0 fpu kept, time on, zbb, child 7\r\n",
        );
        has(&console, "Attempted to kill init! exitcode=0x00002a00");
    }
}

/// Pause: a busybox shell (TM_BUSYBOX: a static x86-64 busybox) on 2 CPUs, one of them in a busy loop, is paused for
/// 3 seconds while it sleeps 1: every CPU holds and the clock stands still, so the shell sees about 1 second pass
/// (/proc/uptime), and the whole run takes the 3 seconds more.
#[test]
#[ignore = "needs a static x86-64 busybox (TM_BUSYBOX), the kernels and the modules built"]
fn pause_holds_every_cpu_and_the_clock() {
    let busybox =
        std::fs::read(std::env::var("TM_BUSYBOX").expect("TM_BUSYBOX: a static x86-64 busybox"))
            .unwrap();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user-pause");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("initramfs.cpio");
    let files = [
        Entry("dev", 0o040755, &[], (0, 0)),
        Entry("dev/console", 0o020600, &[], (5, 1)),
        Entry("dev/null", 0o020666, &[], (1, 3)),
        Entry("bin", 0o040755, &[], (0, 0)),
        Entry("bin/busybox", 0o100755, &busybox, (0, 0)),
        Entry("bin/sh", 0o120777, b"busybox", (0, 0)),
        Entry("proc", 0o040755, &[], (0, 0)),
    ];
    std::fs::write(&image, cpio(&files)).unwrap();
    let (console, took) = boot_machine(serde_json::json!({
        "mib": 512,
        "cpus": 2,
        "initramfs": image.display().to_string(),
        "commandLine": "console=hvc0 rdinit=/bin/sh",
        "script": [
            { "wait": "# ", "type": "busybox mount -t proc p /proc; (while :; do :; done) & echo T0 $(busybox cut \
                -d' ' -f1 /proc/uptime); busybox sleep 1; echo T1 $(busybox cut -d' ' -f1 /proc/uptime); \
                echo PAUSE''DONE\n" },
            { "wait": "T0 ", "pause": 3000 },
        ],
        "until": "PAUSEDONE",
    }));
    let at = |tag: &str| -> f64 {
        console
            .lines()
            .flat_map(|l| l.split('\r'))
            .find_map(|l| l.strip_prefix(tag).map(|n| n.trim().parse().unwrap()))
            .unwrap_or_else(|| panic!("no {tag:?} in the console:\n{console}"))
    };
    let seen = at("T1 ") - at("T0 ");
    assert!(
        (0.9..1.6).contains(&seen),
        "the guest saw {seen} s pass:\n{console}"
    );
    assert!(
        took >= Duration::from_secs(3),
        "the run took {took:?}: the machine did not pause"
    );
    assert!(
        !console.contains("WARNING:") && !console.contains("BUG:"),
        "{console}"
    );
}

/// Several CPUs (each a worker of its own): the kernel brings them up; a process for each, each moved to its own CPU
/// (sched_setaffinity, which moves a task when it is next on its way to user mode), add to a counter they share
/// with atomic adds, all at once; the counter is right and each ran on its CPU (getcpu).
fn several_cpus(cpus: u32, mib: u32) {
    let (console, _) = boot_machine(serde_json::json!({
        "mib": mib,
        "cpus": cpus,
        "initramfs": smp_initramfs().display().to_string(),
        "commandLine": "console=hvc0 panic=-1",
    }));
    has(&console, &format!("SMP: {cpus} CPUs online"));
    let on: Vec<String> = (0..cpus).map(|k| k.to_string()).collect();
    has(
        &console,
        &format!(
            "smp: {cpus} CPUs, counter {}, children on CPUs {}\r\n",
            cpus * 200_000,
            on.join(" ")
        ),
    );
    has(&console, "Attempted to kill init! exitcode=0x00002a00");
    assert!(
        !console.contains("WARNING:") && !console.contains("BUG:"),
        "{console}"
    );
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm user"]
fn several_cpus_in_a_32_bit_memory() {
    several_cpus(4, 512);
}

#[test]
#[ignore = "needs the kernels and the engine built: cargo xtask linux x86_64, cargo xtask wasm user"]
fn sixteen_cpus_in_a_64_bit_memory() {
    several_cpus(16, 4608);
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

/// A workload of the performance goal, as the system product's test runs it (tests/browser/main.rs, `WORKLOADS`):
/// its image, how many processors the goal gives it, its environment, what it runs, how its output is checked, and
/// the output it gives natively.
struct Workload {
    name: &'static str,
    image: &'static str,
    cpus: u32,
    env: &'static str,
    run: &'static str,
    check: &'static str,
    want: &'static str,
}

const WORKLOADS: [Workload; 4] = [
    Workload {
        name: "python",
        image: "wl-py.raw",
        cpus: 1,
        env: "PY=/root/w/venv-rich/bin/python JOBS=1",
        run: "cd /root/w/src/rich && $PY -m pytest -q -p no:cacheprovider tests > /tmp/py.out",
        check: "tail -1 /tmp/py.out",
        want: "8 failed, 948 passed, 25 skipped",
    },
    Workload {
        name: "rust",
        image: "wl-rust.raw",
        cpus: 8,
        env: "JOBS=8",
        run: "/root/w/workloads.sh rust run",
        check: "echo \"RG $(/root/w/out/rg/debug/rg --version | head -1) COUNT $(/root/w/out/rg/debug/rg -c fn \
                /root/w/src/ripgrep/crates/core/main.rs) SHA $(sha256sum /root/w/out/rg/debug/rg | cut -c1-16)\"",
        want: "RG ripgrep 15.2.0 (rev e89fff89ac) COUNT 11 SHA 74acfefbd902de2b",
    },
    Workload {
        name: "node",
        image: "wl-node.raw",
        cpus: 4,
        env: "JOBS=4",
        run: "/root/w/workloads.sh node run",
        check: "cd /root/w/src/typescript && echo \"FILES $(find built -type f | wc -l) SUM $(find built -type f | sort \
                | xargs sha256sum | sha256sum | cut -c1-16)\"; cd /root",
        want: "FILES 162 SUM c1855961bed2a4b6",
    },
    Workload {
        name: "go",
        image: "wl-go.raw",
        cpus: 16,
        env: "JOBS=16",
        run: "/root/w/workloads.sh go run",
        check: "echo \"CADDY $(/root/w/out/caddy version | head -1 | cut -c1-40) SHA $(sha256sum /root/w/out/caddy \
                | cut -c1-16)\"",
        want: "CADDY 72dd0fb067f6d7826c7f79907670ba4a713bfe37 SHA edff8b4a02f420f7",
    },
];

/// The system product's test's password for the image's user (tests/browser/main.rs).
const PASSWORD: &str = "tidemark-test-1";

/// A machine from a fresh copy of `image` in `images` (`cp --reflink=auto`: instant on btrfs) in `dir`, named `name`,
/// with a cloud-init seed as the system product makes it (the image's user renamed alice, with the password):
/// the copy, its size, and the seed's files as the boot runner takes them.
fn cloud_machine(
    images: &Path,
    image: &str,
    dir: &Path,
    name: &str,
) -> (PathBuf, u64, serde_json::Value) {
    std::fs::create_dir_all(dir).unwrap();
    let copy = dir.join(image);
    let copied = Command::new("cp")
        .args(["--reflink=auto", "-f"])
        .arg(images.join(image))
        .arg(&copy)
        .status()
        .unwrap();
    assert!(copied.success(), "{name}: copying {image}");
    let bytes = std::fs::metadata(&copy).unwrap().len();
    // the password as cloud-init takes it (SHA-512 crypt, as the page hashes it)
    let hash = Command::new("openssl")
        .args(["passwd", "-6", PASSWORD])
        .output()
        .expect("run openssl (`nix develop` has it)");
    let hash = String::from_utf8(hash.stdout).unwrap().trim().to_string();
    let seed = dir.join(format!("seed-{name}"));
    std::fs::create_dir_all(&seed).unwrap();
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        seed.join("meta-data"),
        format!("instance-id: \"user-{name}-{id}\"\n"),
    )
    .unwrap();
    // (as the system product's page makes it: packages/machine/src/config.ts, madeCloudInitFiles)
    std::fs::write(
        seed.join("user-data"),
        format!(
            "#cloud-config\nhostname: workload-{name}\nmanage_etc_hosts: true\nfqdn: workload-{name}\nuser: \"alice\"\n\
             password: \"{hash}\"\nchpasswd:\n  expire: False\nusers:\n  - default\n"
        ),
    )
    .unwrap();
    let file = |f: &str| seed.join(f).display().to_string();
    let files = serde_json::json!([
        { "name": "meta-data", "file": file("meta-data") },
        { "name": "user-data", "file": file("user-data") },
    ]);
    (copy, bytes, files)
}

/// The relay the guests' internet goes through (`TM_USER_RELAY`, default ws://127.0.0.1:8765/: the system product's
/// tests' default, `tm-relay`).
fn relay() -> String {
    std::env::var("TM_USER_RELAY").unwrap_or("ws://127.0.0.1:8765/".into())
}

/// A network card on a network Tidemark serves (DHCP, DNS, the gateway at 10.0.2.1) that goes out to the internet
/// through the relay, as the system product's default network.
fn with_network(machine: &mut serde_json::Value) {
    machine["nics"] = serde_json::json!([{ "mac": "52:54:00:12:34:56", "network": "user-test" }]);
    machine["networks"] = serde_json::json!([{
        "id": "user-test", "base": 0x0a00_0200u32, "prefix": 24, "services": true, "internet": true
    }]);
    machine["relay"] = serde_json::json!({ "url": relay(), "user": "", "password": "" });
}

/// Debian (the Python workload's image) on 4 CPUs with a network card: it boots with systemd to its login prompt;
/// alice logs in and becomes root; the guest has 4 CPUs, which run 4 jobs at once; its card got an address from
/// Tidemark's DHCP, and a file comes from the internet through the relay (DNS and HTTP); the power button powers it
/// off in order.
#[test]
#[ignore = "needs the workloads' images (TM_WORKLOADS), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_on_four_cpus_with_the_network() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debian");
    let (image, bytes, seed) = cloud_machine(&images, "wl-py.raw", &dir, "debian");
    let mut machine = serde_json::json!({
        "mib": 2000,
        "cpus": 4,
        "commandLine": "console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "seed": seed,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": "echo CPUS $(nproc); for i in 1 2 3 4; do ( s=0; for j in $(seq 1 20000); do \
                s=$((s+j)); done; echo JOB $s ) & done; wait; ip -c=never -4 -br addr show enp0s2; curl -s -o /dev/null -w \
                'HTTP %{http_code}\\n' http://deb.debian.org/debian/dists/trixie/Release; echo NET''DONE\n" },
            // (and the power button: the guest powers off in order)
            { "wait": "NETDONE", "button": "power" },
        ],
    });
    with_network(&mut machine);
    let (console, _) = boot_machine(machine);
    std::fs::write(dir.join("debian.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    has(&console, "SMP: 4 CPUs online");
    has(&console, "CPUS 4");
    assert_eq!(console.matches("JOB 200010000").count(), 4, "{console}");
    has(&console, "10.0.2.2/24");
    has(&console, "HTTP 200");
    has(&console, "systemd-shutdown[1]: Powering off.");
    has(&console, "the machine stopped: the kernel powered off");
}

/// Debian (the Python workload's image) with a screen and two CD/DVD drives, one holding Debian's netinst ISO
/// (TM_IMAGES) and one empty: the virtio GPU's frame buffer is the kernel's console on a 1280x800 screen, the tablet and
/// the keyboard are there and a key reaches the keyboard's events, and the ISO reads as it is (its volume descriptor's
/// bytes, its files mounted). Then the machine is saved (Suspend) and goes on from its save: the screen shows again,
/// the ISO still reads the same, and a key still arrives.
#[test]
#[ignore = "needs the workloads' images (TM_WORKLOADS), the ISO (TM_IMAGES), the kernels and the modules built"]
fn debian_has_a_screen_and_cd_drives() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    let iso = PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the ISO"))
        .join("debian-13.8.0-amd64-netinst.iso");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debian-screen");
    let (image, bytes, seed) = cloud_machine(&images, "wl-py.raw", &dir, "screen");
    // the ISO's primary volume descriptor (sector 16, 2048 bytes), as the guest should read it
    let pvd = {
        use std::io::{Read, Seek};
        let mut f = std::fs::File::open(&iso).unwrap();
        f.seek(std::io::SeekFrom::Start(16 * 2048)).unwrap();
        let mut b = vec![0u8; 2048];
        f.read_exact(&mut b).unwrap();
        let out = Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.take().unwrap().write_all(&b)?;
                c.wait_with_output()
            })
            .unwrap();
        String::from_utf8(out.stdout).unwrap()[..16].to_string()
    };
    // what the guest reads of the screen's devices, the drives and the keyboard (a key's event: `tag` before it)
    let look = |tag: &str| {
        format!(
            "echo FB $(cat /sys/class/graphics/fb0/name); grep -h Name /proc/bus/input/devices | tr '\\n' ' '; echo; \
             lsblk -d -n -o NAME,TYPE,RM /dev/sr0 /dev/sr1 | tr -s ' ' | sed 's/^/DRIVE /'; \
             echo PVD $(dd if=/dev/sr0 bs=2048 skip=16 count=1 2>/dev/null | sha256sum | cut -c1-16); \
             mount -o ro /dev/sr0 /mnt && echo INFO $(cat /mnt/.disk/info); umount /mnt; \
             E=$(grep -l -i keyb /sys/class/input/event*/device/name | head -1 | cut -d/ -f5); \
             (timeout 15 head -c 48 /dev/input/$E | od -An -tx1 | tr -d '\\n' | sed 's/^/{tag} /'; echo) & \
             sleep 2; echo SEND''KEY\n"
        )
    };
    let saved = serde_json::json!({
        "memory": dir.join("memory").display().to_string(),
        "state": dir.join("state").display().to_string(),
    });
    let first = serde_json::json!({
        "mib": 2000,
        "cpus": 2,
        "commandLine": "console=tty0 console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "cds": [{ "file": iso.display().to_string(), "bytes": std::fs::metadata(&iso).unwrap().len() }, null],
        "screen": { "threeD": false },
        "seed": seed,
        "saveTo": saved,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": look("KEYEV") },
            // (A, pressed and released, as scan code set 1)
            { "wait": "SENDKEY", "keys": [[0x1e, 1], [0x9e, 1]] },
            { "wait": "KEYEV", "type": "sleep 1; echo SAVING\n" },
            { "wait": "\nSAVING", "suspend": true },
        ],
    });
    let (console, _) = boot_machine(first.clone());
    std::fs::write(dir.join("first.log"), &console).unwrap();
    // (EV_KEY, KEY_A, pressed)
    let pressed = "01 00 1e 00 01 00 00 00";
    for what in [
        "[host] screen: 1280x800",
        "FB virtio_gpudrmfb",
        "N: Name=\"Tidemark tablet\" N: Name=\"Tidemark keyboard\"",
        "DRIVE sr0 rom 1",
        "DRIVE sr1 rom 1",
        &format!("PVD {pvd}"),
        "INFO Debian GNU/Linux 13",
        pressed,
        "the machine stopped: saved",
    ] {
        has(&console, what);
    }
    let mut second = first;
    second.as_object_mut().unwrap().remove("saveTo");
    second["restore"] = saved;
    second["script"] = serde_json::json!([
        { "wait": "wasm: the machine was restored", "type": "\n" },
        { "wait": "# ", "type": look("AGAINEV") },
        { "wait": "SENDKEY", "keys": [[0x1e, 1], [0x9e, 1]] },
        { "wait": "AGAINEV", "type": "echo SCREEN''DONE\n" },
        { "wait": "SCREENDONE", "button": "power" },
    ]);
    let (console, _) = boot_machine(second);
    std::fs::write(dir.join("second.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    has(&console, "[host] screen: 1280x800");
    has(&console, &format!("PVD {pvd}"));
    has(&console, "INFO Debian GNU/Linux 13");
    assert!(
        console
            .lines()
            .any(|l| l.contains("AGAINEV") && l.contains(pressed)),
        "no key after the restore:\n{console}"
    );
    has(&console, "the machine stopped: the kernel powered off");
    assert!(
        !console.contains("WARNING:") && !console.contains("BUG:"),
        "{console}"
    );
}

/// Docker on Debian (the Python workload's image) on 4 CPUs with a network card: Debian's docker.io installs from the
/// internet through the relay, its daemon runs, and containers run: alpine (pulled through the relay), its network
/// (NAT through the bridge to the internet) and its cgroup (v2), and nginx with a published port that answers.
#[test]
#[ignore = "needs the workloads' images (TM_WORKLOADS), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn docker_runs_containers() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("docker");
    let (image, bytes, seed) = cloud_machine(&images, "wl-py.raw", &dir, "docker");
    let mut machine = serde_json::json!({
        "mib": 4000,
        "cpus": 4,
        "commandLine": "console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "seed": seed,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": "export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null 2>&1; \
                apt-get install -y -qq docker.io >/tmp/apt.log 2>&1; echo APT rc=$?; echo DOCKERD $(systemctl \
                is-active docker); docker run --rm alpine echo HELLO-FROM-CONTAINER; docker run --rm alpine sh -c \
                'wget -qO- http://deb.debian.org/debian/dists/trixie/Release | head -1; echo CG $(cat /proc/self/cgroup)'; \
                docker run -d --name web -p 8080:80 nginx:alpine >/dev/null; sleep 3; curl -s -o /dev/null -w \
                'NGINX %{http_code}\\n' http://127.0.0.1:8080/; docker rm -f web >/dev/null; echo DOCKER''DONE\n" },
            { "wait": "DOCKERDONE", "button": "power" },
        ],
    });
    with_network(&mut machine);
    let (console, _) = boot_machine(machine);
    std::fs::write(dir.join("docker.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    has(&console, "APT rc=0");
    has(&console, "DOCKERD active");
    has(&console, "HELLO-FROM-CONTAINER");
    has(&console, "Origin: Debian");
    has(&console, "CG 0::/");
    has(&console, "NGINX 200");
    has(&console, "the machine stopped: the kernel powered off");
}

/// Debian's own arm64 cloud image (TM_DEBIAN_ARM64: debian-13-genericcloud-arm64 as a raw image, `qemu-img convert
/// -O raw`), unchanged, on 4 CPUs of the AArch64 kernel with a network card: it boots with systemd to its login prompt
/// with nothing failed; alice logs in and becomes root; 4 jobs run at once; its card got an address from Tidemark's
/// DHCP and a file comes from the internet through the relay; Python runs; the power button powers it off in order.
#[test]
#[ignore = "needs Debian's arm64 image (TM_DEBIAN_ARM64), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_arm64_on_four_cpus_with_the_network() {
    let image = PathBuf::from(
        std::env::var("TM_DEBIAN_ARM64").expect("TM_DEBIAN_ARM64: Debian's arm64 cloud image, raw"),
    );
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debian-arm64");
    let (image, bytes, seed) = cloud_machine(
        image.parent().unwrap(),
        image.file_name().unwrap().to_str().unwrap(),
        &dir,
        "arm64",
    );
    let mut machine = serde_json::json!({
        "isa": "aarch64",
        "mib": 2000,
        "cpus": 4,
        "commandLine": "console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "seed": seed,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": "echo MACHINE $(uname -m) CPUS $(nproc); for i in 1 2 3 4; do ( s=0; for j in \
                $(seq 1 20000); do s=$((s+j)); done; echo JOB $s ) & done; wait; ip -c=never -4 -br addr show enp0s3; \
                curl -s -o /dev/null -w 'HTTP %{http_code}\\n' http://deb.debian.org/debian/dists/trixie/Release; \
                python3 -c 'import math; print(\"PY\", math.factorial(20))'; echo STATE $(systemctl is-system-running); \
                echo NET''DONE\n" },
            { "wait": "NETDONE", "button": "power" },
        ],
    });
    with_network(&mut machine);
    let (console, _) = boot_machine(machine);
    std::fs::write(dir.join("debian.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    has(&console, "SMP: 4 CPUs online");
    has(&console, "MACHINE aarch64 CPUS 4");
    assert_eq!(console.matches("JOB 200010000").count(), 4, "{console}");
    has(&console, "10.0.2.2/24");
    has(&console, "HTTP 200");
    has(&console, "PY 2432902008176640000");
    has(&console, "STATE running");
    has(&console, "systemd-shutdown[1]: Powering off.");
    has(&console, "the machine stopped: the kernel powered off");
}

/// Debian's own riscv64 cloud image (TM_DEBIAN_RISCV64: debian-13-generic-riscv64 as a raw image, `qemu-img convert
/// -O raw`; Debian makes no genericcloud image for riscv64), unchanged, on 4 CPUs of the RISC-V kernel with a network
/// card, as [`debian_arm64_on_four_cpus_with_the_network`].
#[test]
#[ignore = "needs Debian's riscv64 image (TM_DEBIAN_RISCV64), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_riscv64_on_four_cpus_with_the_network() {
    let image = PathBuf::from(
        std::env::var("TM_DEBIAN_RISCV64")
            .expect("TM_DEBIAN_RISCV64: Debian's riscv64 cloud image, raw"),
    );
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("debian-riscv64");
    let (image, bytes, seed) = cloud_machine(
        image.parent().unwrap(),
        image.file_name().unwrap().to_str().unwrap(),
        &dir,
        "riscv64",
    );
    let mut machine = serde_json::json!({
        "isa": "riscv64",
        "mib": 2000,
        "cpus": 4,
        "commandLine": "console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "seed": seed,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": "echo MACHINE $(uname -m) CPUS $(nproc); for i in 1 2 3 4; do ( s=0; for j in \
                $(seq 1 20000); do s=$((s+j)); done; echo JOB $s ) & done; wait; ip -c=never -4 -br addr show enp0s3; \
                curl -s -o /dev/null -w 'HTTP %{http_code}\\n' http://deb.debian.org/debian/dists/trixie/Release; \
                python3 -c 'import math; print(\"PY\", math.factorial(20))'; echo STATE $(systemctl is-system-running); \
                echo NET''DONE\n" },
            { "wait": "NETDONE", "button": "power" },
        ],
    });
    with_network(&mut machine);
    let (console, _) = boot_machine(machine);
    std::fs::write(dir.join("debian.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    has(&console, "SMP: 4 CPUs online");
    has(&console, "MACHINE riscv64 CPUS 4");
    assert_eq!(console.matches("JOB 200010000").count(), 4, "{console}");
    has(&console, "10.0.2.2/24");
    has(&console, "HTTP 200");
    has(&console, "PY 2432902008176640000");
    has(&console, "STATE running");
    has(&console, "systemd-shutdown[1]: Powering off.");
    has(&console, "the machine stopped: the kernel powered off");
}

/// Suspend: Debian on 2 CPUs with a network card, logged in, a counter running in the background, is saved (its memory
/// and its devices' state, in two files) and stops; another machine goes on from the files: the shell answers, the
/// counter goes on counting, the wall clock is right, both CPUs run programs, timers fire, the card keeps its address,
/// nothing warns (also after half a minute, longer than RCU's stall timeout), and the power button powers it off.
#[test]
#[ignore = "needs the workloads' images (TM_WORKLOADS), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_suspends_and_resumes() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    suspends_and_resumes("x86_64", &images.join("wl-py.raw"), "suspend");
}

/// Suspend as [`debian_suspends_and_resumes`], with Debian's own arm64 cloud image (TM_DEBIAN_ARM64, raw) on the
/// AArch64 kernel.
#[test]
#[ignore = "needs Debian's arm64 image (TM_DEBIAN_ARM64), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_arm64_suspends_and_resumes() {
    let image = PathBuf::from(
        std::env::var("TM_DEBIAN_ARM64").expect("TM_DEBIAN_ARM64: Debian's arm64 cloud image, raw"),
    );
    suspends_and_resumes("aarch64", &image, "suspend-arm64");
}

/// Suspend as [`debian_suspends_and_resumes`], with Debian's own riscv64 cloud image (TM_DEBIAN_RISCV64, raw) on the
/// RISC-V kernel.
#[test]
#[ignore = "needs Debian's riscv64 image (TM_DEBIAN_RISCV64), the relay (TM_USER_RELAY), the kernels and the modules built"]
fn debian_riscv64_suspends_and_resumes() {
    let image = PathBuf::from(
        std::env::var("TM_DEBIAN_RISCV64")
            .expect("TM_DEBIAN_RISCV64: Debian's riscv64 cloud image, raw"),
    );
    suspends_and_resumes("riscv64", &image, "suspend-riscv64");
}

/// Debian (the image at `image`, for instruction set `isa`) on 2 CPUs saved and restored: the test of
/// [`debian_suspends_and_resumes`].
fn suspends_and_resumes(isa: &str, image: &Path, name: &str) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let (image, bytes, seed) = cloud_machine(
        image.parent().unwrap(),
        image.file_name().unwrap().to_str().unwrap(),
        &dir,
        name,
    );
    let saved = serde_json::json!({
        "memory": dir.join("memory").display().to_string(),
        "state": dir.join("state").display().to_string(),
    });
    let mut first = serde_json::json!({
        "isa": isa,
        "mib": 2000,
        "cpus": 2,
        "commandLine": "console=hvc0 root=/dev/vda1 ro",
        "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
        "seed": seed,
        "saveTo": saved,
        "script": [
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": "(i=0; while true; do i=$((i+1)); echo $i > /tmp/count; sleep 0.2; done) & \
                sleep 2; echo SAVING\n" },
            { "wait": "\nSAVING", "suspend": true },
        ],
    });
    with_network(&mut first);
    let (console, _) = boot_machine(first.clone());
    std::fs::write(dir.join("first.log"), &console).unwrap();
    has(&console, "the machine stopped: saved");
    let mut second = first;
    second.as_object_mut().unwrap().remove("saveTo");
    second["restore"] = saved;
    second["script"] = serde_json::json!([
        { "wait": "wasm: the machine was restored", "type": "\n" },
        { "wait": "# ", "type": "echo A $(cat /tmp/count); sleep 2; echo B $(cat /tmp/count); echo WALL $(date +%s); \
            for c in 0 1; do \
            taskset -c $c echo ON$c; done; ip -c=never -4 -br addr; sleep 25; echo LATER$((1+1))\n" },
        { "wait": "LATER2", "button": "power" },
    ]);
    let (console, _) = boot_machine(second);
    std::fs::write(dir.join("second.log"), &console).unwrap();
    let _ = std::fs::remove_file(&image);
    // (a line may start with the terminal's control codes, before a carriage return)
    let count = |tag: &str| -> u64 {
        console
            .lines()
            .flat_map(|l| l.split('\r'))
            .find_map(|l| l.strip_prefix(tag).map(|n| n.trim().parse().unwrap_or(0)))
            .unwrap_or(0)
    };
    assert!(
        count("B ") > count("A ") && count("A ") > 0,
        "the counter did not go on:\n{console}"
    );
    // (the wall clock is the host's again, not behind by the time the machine was stopped)
    let host = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        host.abs_diff(count("WALL ")) < 120,
        "the wall clock is {}, not {host}",
        count("WALL ")
    );
    has(&console, "ON0");
    has(&console, "ON1");
    has(&console, "10.0.2.2/24");
    has(&console, "LATER2");
    has(&console, "the machine stopped: the kernel powered off");
    assert!(
        !console.contains("WARNING:") && !console.contains("BUG:") && !console.contains("stall"),
        "{console}"
    );
}

/// The four workloads, each on a machine of its own from a fresh copy of its image (`TM_WORKLOADS`: the directory of
/// wl-py.raw, wl-rust.raw, wl-node.raw and wl-go.raw; `TM_WORKLOADS_ONLY` chooses some, as `python,go`), 2,000 MiB,
/// with a cloud-init seed as the system product makes it (the image's user renamed alice, with the password): log in,
/// become root, prepare, run, check, as the system product's test does. On one processor for now (the goal's numbers
/// of processors come with SMP). The copies are made with `cp --reflink=auto` (instant on btrfs), beside the test's
/// temporary files. Measurement as well as a check: the time each takes is printed.
#[test]
#[ignore = "needs the workloads' images (TM_WORKLOADS), the kernels and the modules built, and takes long"]
fn four_workloads() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    let only = std::env::var("TM_WORKLOADS_ONLY").unwrap_or("python,rust,node,go".into());
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("workloads");
    std::fs::create_dir_all(&dir).unwrap();
    let mut failed = Vec::new();
    for w in WORKLOADS
        .iter()
        .filter(|w| only.split(',').any(|o| o.trim() == w.name))
    {
        let (image, bytes, seed) = cloud_machine(&images, w.image, &dir, w.name);
        let script = serde_json::json!([
            // (cloud-init sets the password in its last stages, after the login prompt may show)
            { "wait": "cloud-init.target", "type": "" },
            { "wait": "login:", "type": "alice\n" },
            { "wait": "Password:", "type": format!("{PASSWORD}\n") },
            { "wait": "$ ", "type": "sudo -i\n" },
            { "wait": "# ", "type": format!(
                ". /root/.tmenv; export W=/root/w HOME=/root {}; /root/w/workloads.sh {} prepare; sync; \
                 echo prep''ared $?\n", w.env, w.name) },
            { "wait": "prepared ", "type": format!(
                "s=$(date +%s%N); {}; rc=$?; e=$(date +%s%N); echo \"RES\"\"ULT rc=$rc wall_ms=$(( (e - s) / \
                 1000000 ))\"\n", w.run) },
            { "wait": "RESULT rc=", "type": format!("{}; echo CHECK''DONE\n", w.check) },
        ]);
        let mut machine = serde_json::json!({
            "mib": 2000,
            "cpus": w.cpus,
            "commandLine": "console=hvc0 root=/dev/vda1 ro",
            "disks": [{ "file": image.display().to_string(), "bytes": bytes }],
            "seed": seed,
            "script": script,
            "until": "CHECKDONE",
        });
        with_network(&mut machine);
        let (console, took) = boot_machine(machine);
        std::fs::write(dir.join(format!("{}.log", w.name)), &console).unwrap();
        // (the line may start with the terminal's control codes: bash's bracketed paste mode)
        let result = console
            .lines()
            .find_map(|l| l.find("RESULT rc=").map(|at| l[at..].trim_end()))
            .unwrap_or("no result");
        // (pytest ends with 1 when tests fail, as 8 do natively too)
        let rc_ok = if w.name == "python" { "rc=1 " } else { "rc=0 " };
        let ok = result.contains(rc_ok) && console.contains(w.want);
        println!(
            "{}: {} processors; {result}; {:.0} s in all; the output is the native one: {ok}",
            w.name,
            w.cpus,
            took.as_secs_f64()
        );
        if !ok {
            failed.push(w.name);
        }
        let _ = std::fs::remove_file(&image);
    }
    assert!(
        failed.is_empty(),
        "{failed:?}: see their logs in {}",
        dir.display()
    );
}
