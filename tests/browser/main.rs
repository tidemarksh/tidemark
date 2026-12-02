//! The machines in the browser, the same way for every instruction set: the web UI (the dev server,
//! `TM_BROWSER_URL`, default http://localhost:5173/) in a Chromium the test starts with a new profile, the relay at
//! `TM_BROWSER_RELAY` (default ws://127.0.0.1:8765/) for the guest's internet.
//!
//! - `a_cloud_machine_works`: a machine from Debian 13's genericcloud image (two processors, 2000 MiB, the default
//!   network card, the serial terminal) boots to its login prompt; the guest answers as natively (tests/native.rs);
//!   DNS and apt through the relay; both processors work at once (a parallel build that is faster than a serial one,
//!   a counter two processes share under a lock); Suspend and resume (the guest goes on).
//! - `an_iso_boots`: a machine from Debian 13's netinst ISO boots its installer from the CD/DVD drive.
//! - `sizes_boot`: machines of the create dialog's sizes (2, 4 and 8 GiB) boot, and the guest uses all its memory.
//! - `virgl_draws`: a cloud machine with a VirGL GPU gets Debian's generic kernel (the cloud kernel has no DRM) and
//!   the test programs, restarts on it, and draws through the browser's WebGL2: EGL's renderer is virgl, kmscube
//!   draws (a screenshot is kept), glmark2 gives a score, and the renderer's recorded GL state matched WebGL's at
//!   every context switch (`virgl-check`). Headless Chromium draws with SwiftShader; `TM_BROWSER_HEAD` gives it a
//!   window and the real GPU.
//! - `vulkan_draws`: the same machine with the guest's Vulkan offered (the machine tab's `vulkan`): the kernel takes the
//!   virtio GPU's blobs, context init and host visible region, vulkaninfo finds the renderer's device, and a small
//!   program draws the same pictures with it as with lavapipe (headless, on SwiftShader's WebGPU), its mapped memory as
//!   fast as RAM and a 256 MiB upload whole; vkcube turns on the screen, vkmark gives a score.
//!
//! - `four_workloads`: four builds that measure the speed (Python's, Rust's, Node's, Go's), each in an x86 machine of
//!   its own made from its disk image (`TM_WORKLOADS`: the directory of wl-py.raw, wl-rust.raw, wl-node.raw and
//!   wl-go.raw; `TM_WORKLOADS_ONLY` chooses some, as `python,go`; `TM_WORKLOADS_TWICE` runs each build a second time,
//!   on what the first translated): Python's on 1 processor, Rust's on 8, Node's on 4,
//!   Go's on 16, 2000 MiB each; the time each takes and that its output is the one it gives natively
//!  . Measurement, not a check of the product: only this test needs `TM_WORKLOADS`.
//! - `ubuntu_install`: an Ubuntu server image made to install unattended (`TM_UBUNTU_ISO`) in a machine of the Medium
//!   size: how long until the installed system powers off. Measurement, not a check of the product.
//! - `omarchy_desktop`: an installed Omarchy's disk (`TM_OMARCHY`, its passphrase and password `TM_OMARCHY_PASSWORD`)
//!   in a machine of the Medium size with a VirGL GPU (`TM_OMARCHY_DISPLAY` another): how long to the desktop, and
//!   how long opening a terminal window takes there, timed in the guest. Measurement, not a check of the product.
//! - `basic_operations`: the basic operations every use of a machine is made of (programs started for the first
//!   time, system calls, page faults, fork and exec, pipes, sleeps, integer, floating-point and vector work, the disk),
//!   timed in an x86 machine from Debian's cloud image by a program (`TM_BENCH`: a static build of
//!   `tests/browser/tmbench.c`) that the user-data writes. Measurement, to compare with the same image under another
//!   emulator.
//!
//! They need the images (`TM_IMAGES`: debian-13-genericcloud-amd64.qcow2, -arm64.qcow2, debian-13-generic-riscv64.qcow2,
//! debian-13.8.0-amd64-netinst.iso, -arm64-netinst.iso, -riscv64-netinst.iso) and take long, so they run only when asked:
//!
//! ```sh
//! TM_IMAGES=<directory> cargo test -p tm-tests --test browser -- --ignored --nocapture --test-threads 1
//! ```
//!
//! `TM_BROWSER_MACHINES` (default `x86_64-q35,aarch64-virt,riscv64-virt`) chooses the machine kinds, and the light kinds
//! of their instruction sets. With `TM_BROWSER_KEEP`, a failed check or a wait that timed out leaves the machine running
//! for an hour; with `TM_BROWSER_DESCRIBE=<seconds>`, the
//! machine's state goes to its log when the guest's console stays silent that long (both for diagnosis). Profiles and
//! screenshots are kept in `target/browser/`.

mod web;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use web::{Machine, NewMachine, Web};

const PASSWORD: &str = "tidemark-test-1";
const SHA: &str = "eebe38051480245b7da6d408af6748766362eedb5c0478ca15d8c477cc3f0b56";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn kinds() -> Vec<String> {
    env_or(
        "TM_BROWSER_MACHINES",
        "x86_64-q35,aarch64-virt,riscv64-virt",
    )
    .split(',')
    .map(|s| s.trim().to_string())
    .collect()
}

/// The instruction set's name for itself (uname -m), and its images' names.
fn machine(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind {
        "x86_64-q35" => (
            "x86_64",
            "debian-13-genericcloud-amd64.qcow2",
            "debian-13.8.0-amd64-netinst.iso",
        ),
        "aarch64-virt" => (
            "aarch64",
            "debian-13-genericcloud-arm64.qcow2",
            "debian-13.8.0-arm64-netinst.iso",
        ),
        // (Debian makes no genericcloud image for riscv64: the generic one, with cloud-init too)
        "riscv64-virt" => (
            "riscv64",
            "debian-13-generic-riscv64.qcow2",
            "debian-13.8.0-riscv64-netinst.iso",
        ),
        _ => panic!("no machine kind {kind}"),
    }
}

fn images() -> PathBuf {
    PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"))
}

/// A Chromium with a new profile for this test, on the web UI, with the relay set.
async fn browser(test: &str, kind: &str) -> (Web, PathBuf) {
    let dir = root().join(format!(
        "target/browser/{test}-{kind}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let web = Web::launch(
        &env_or("TM_BROWSER_URL", "http://localhost:5173/"),
        &dir.join("profile"),
    )
    .await;
    web.set_relay(&env_or("TM_BROWSER_RELAY", "ws://127.0.0.1:8765/"))
        .await;
    web.enable_internet().await;
    (web, dir)
}

/// A PC machine whose guest reboots (cloud-init's power_state, once its first boot is done) starts again and boots its
/// disk a second time, as a PC does: the guest's reset is not a power off.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay"]
async fn a_machine_starts_again_when_its_guest_reboots() {
    // (each boot counted on the disk and said on the serial line; the reboot after the first)
    const USER_DATA: &str = "#cloud-config\n\
        bootcmd:\n  - [sh, -c, 'n=$(( $(cat /var/lib/tm-boots 2>/dev/null || echo 0) + 1 )); echo $n > /var/lib/tm-boots; echo TM-BOOT $n > /dev/ttyS0 2>/dev/null || echo TM-BOOT $n > /dev/console']\n\
        power_state:\n  mode: reboot\n  delay: now\n";
    for kind in kinds() {
        let (_, image, _) = machine(&kind);
        let (web, dir) = browser("reboot", &kind).await;
        let id = web
            .create(&NewMachine {
                card: "From a cloud image",
                image: &images().join(image),
                name: &format!("reboot-{kind}"),
                kind: &kind,
                display: "Serial terminal only",
                password: Some(PASSWORD),
                size: None,
                cpus: None,
                user_data: Some(USER_DATA),
            })
            .await;
        let m = web.open_machine(&id, &dir).await;
        m.start().await;
        m.wait_line("the first boot", Duration::from_secs(1800), |l| {
            l.contains("TM-BOOT 1")
        })
        .await;
        m.wait_line("the guest's reboot", Duration::from_secs(1800), |l| {
            l.contains("reboot: Restarting system")
        })
        .await;
        m.wait_line("the second boot", Duration::from_secs(1800), |l| {
            l.contains("TM-BOOT 2")
        })
        .await;
        m.wait_status("Running", Duration::from_secs(60)).await;
        eprintln!("{kind}: rebooted by its guest and booted again");
    }
}

/// A light machine (Linux on Tidemark's own kernel: `@tidemarksh/user`) of each instruction set, made from Debian's own
/// cloud image in the create dialog's "Linux, light" card (the page imports the image into the origin's private file
/// system, as for any machine): it boots with systemd to its login prompt, gives the native answers, reaches the
/// internet through the relay, uses both CPUs, and powers off.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, the light kernels built"]
async fn a_light_machine_works() {
    for (kind, system) in [
        ("x86_64-light", "x86_64-q35"),
        ("aarch64-light", "aarch64-virt"),
        ("riscv64-light", "riscv64-virt"),
    ] {
        let (uname, image, _) = machine(system);
        let (web, dir) = browser("light", kind).await;
        let name = format!("light-{kind}");
        let id = web
            .create(&NewMachine {
                card: "Linux, light",
                image: &images().join(image),
                name: &name,
                kind,
                display: "",
                password: Some(PASSWORD),
                size: None,
                cpus: None,
                user_data: None,
            })
            .await;
        let m = web.open_machine(&id, &dir).await;
        let t = Instant::now();
        m.start().await;
        m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
            l.contains(" login:")
        })
        .await;
        let to_login = t.elapsed();
        m.login("alice", PASSWORD).await;
        let answers = m
            .run(
                1,
                "uname -m; cloud-init status; nproc; \
                 python3 -c 'import hashlib; print(hashlib.sha256(b\"tidemark\").hexdigest())'; \
                 systemctl is-system-running",
                Duration::from_secs(300),
            )
            .await;
        m.expect(
            &format!("{kind}: the guest's answers"),
            answers,
            [uname, "status: done", "2", SHA, "running"],
        )
        .await;
        let net = m
            .run(
                2,
                "getent hosts deb.debian.org > /dev/null && echo DNS-OK; \
                 curl -s -o /dev/null -w 'HTTP %{http_code}\\n' http://deb.debian.org/debian/dists/trixie/Release",
                Duration::from_secs(600),
            )
            .await;
        m.expect(&format!("{kind}: the network"), net, ["DNS-OK", "HTTP 200"])
            .await;
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
        eprintln!("{kind}: login prompt after {:.0} s", to_login.as_secs_f64());
    }
}

/// A light machine from an existing disk (Debian's x86-64 cloud image, imported as a disk: no cloud-init seed): it
/// boots as it is to its login prompt.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server, the light kernels built"]
async fn a_light_machine_boots_an_existing_disk() {
    let (_, image, _) = machine("x86_64-q35");
    let (web, dir) = browser("light-disk", "x86_64-light").await;
    let id = web
        .create(&NewMachine {
            card: "Linux, light: A disk image",
            image: &images().join(image),
            name: "light-disk",
            kind: "x86_64-light",
            display: "",
            password: None,
            size: None,
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine(&id, &dir).await;
    m.start().await;
    m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
        l.contains(" login:")
    })
    .await;
    std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
}

/// A light machine with a screen (a VirtIO-GPU, the tablet and the keyboard): the screen shows the kernel's console
/// and a login prompt on tty1, and what is typed on the screen's keyboard reaches it (alice logs in there and makes a
/// file, which the terminal sees).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server, the light kernels built"]
async fn a_light_machine_has_a_screen() {
    let (_, image, _) = machine("x86_64-q35");
    // (one the screen's keys can type: letters and digits)
    let password = "screenkeys1";
    let (web, dir) = browser("light-screen", "x86_64-light").await;
    let id = web
        .create(&NewMachine {
            card: "Linux, light",
            image: &images().join(image),
            name: "light-screen",
            kind: "x86_64-light",
            display: "VirtIO-GPU",
            password: Some(password),
            size: None,
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine(&id, &dir).await;
    m.start().await;
    m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
        l.contains(" login:")
    })
    .await;
    let mut lit = false;
    for _ in 0..60 {
        lit = m.screen_lit().await;
        if lit {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    m.screenshot(&dir.join("screen.png")).await;
    assert!(lit, "the screen shows nothing");
    // on the terminal first: alice's password is set once she can log in (cloud-init sets it)
    m.click("Terminal").await;
    m.login("alice", password).await;
    // on the screen: tty1's login, and a file
    m.click("Screen").await;
    m.keys("alice\n").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    m.keys(&format!("{password}\n")).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    m.keys("touch screenkeys\n").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    m.screenshot(&dir.join("typed.png")).await;
    m.click("Terminal").await;
    let typed = m.run(1, "ls ~/screenkeys", Duration::from_secs(120)).await;
    m.expect(
        "x86_64-light: keys on the screen",
        typed,
        ["/home/alice/screenkeys"],
    )
    .await;
    std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
}

/// A light machine of `kind` (its system kind's image: Debian's cloud image) with a VirGL GPU, started on the machine
/// tab with `parameters`, alice logged in on the terminal and `packages` installed (through the relay): Tidemark's own
/// kernel has the GPU's driver, so there is no other kernel to install, as `on_the_generic_kernel` does.
async fn on_a_light_machine(
    kind: &str,
    system: &str,
    test: &str,
    packages: &str,
    parameters: &[&str],
) -> (Web, PathBuf, Machine) {
    let (_, image, _) = machine(system);
    let (web, dir) = browser(test, kind).await;
    let name = format!("{test}-{kind}");
    let id = web
        .create(&NewMachine {
            card: "Linux, light",
            image: &images().join(image),
            name: &name,
            kind,
            display: "VirGL GPU",
            password: Some(PASSWORD),
            size: None,
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine_with(&id, &dir, parameters).await;
    m.click("Terminal").await;
    m.start().await;
    m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
        l.contains(" login:")
    })
    .await;
    m.login("alice", PASSWORD).await;
    let installed = m
        .run(
            1,
            &format!(
                "sudo apt-get update -qq > /dev/null 2>&1; \
                 sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq {packages} > /dev/null 2>&1; echo APT $?"
            ),
            Duration::from_secs(3600),
        )
        .await;
    // (its last line: what the console shows meanwhile is on the same terminal, hvc0, as systemd's lines when a
    // package makes it reload)
    let last: Vec<String> = installed.last().cloned().into_iter().collect();
    m.expect(&format!("{kind}: the packages"), last, ["APT 0"])
        .await;
    (web, dir, m)
}

/// The light machines' kinds, and the system kinds whose images they boot.
const LIGHT: [(&str, &str); 3] = [
    ("x86_64-light", "x86_64-q35"),
    ("aarch64-light", "aarch64-virt"),
    ("riscv64-light", "riscv64-virt"),
];

/// The light kinds whose instruction sets' PC kinds `TM_BROWSER_MACHINES` names.
fn light() -> Vec<(&'static str, &'static str)> {
    let kinds = kinds();
    LIGHT
        .into_iter()
        .filter(|(_, system)| kinds.iter().any(|k| k == system))
        .collect()
}

/// A light machine's 3D (a VirGL GPU: the guest's OpenGL, rendered by the page's GPU worker), as `virgl_draws` for the
/// PC machines: Mesa's renderer is virgl, kmscube draws on the screen, glmark2 gives a score, and the
/// renderer's recorded GL state agrees with WebGL's. Suspended while kmscube draws and resumed, the same kmscube goes
/// on drawing on the renderer made again (its contexts, objects and resources' contents restored), and glmark2 runs
/// after it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, the light kernels built, and takes long"]
async fn a_light_machine_draws_3d() {
    for (kind, system) in light() {
        let (_web, dir, m) = on_a_light_machine(
            kind,
            system,
            "light-3d",
            "kmscube mesa-utils glmark2-es2-drm",
            &["virgl-check"],
        )
        .await;
        let renderer = m
            .run(
                2,
                "ls /dev/dri | tr '\\n' ' '; echo; \
                 sudo eglinfo -B -p gbm 2>&1 | grep -m1 'OpenGL ES profile renderer'",
                Duration::from_secs(300),
            )
            .await;
        if !(renderer.len() == 2 && renderer[0].contains("card0") && renderer[1].contains("virgl"))
        {
            let kernel = m
                .run(
                    9,
                    "sudo dmesg -t | grep -a -E 'drm|virtio' | head -12",
                    Duration::from_secs(120),
                )
                .await;
            let log = m.log().await;
            std::fs::write(dir.join("log.txt"), &log).unwrap();
            panic!("{kind}: the GPU: {renderer:?}\nthe kernel: {kernel:?}\nthe tab's log:\n{log}");
        }
        // kmscube on the screen: a screenshot while it draws
        m.line("clear; sudo timeout 20 kmscube > /tmp/kms.log 2>&1; echo KMS-DONE")
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.click("Screen").await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        m.screenshot(&dir.join("kmscube.png")).await;
        let drawn = m.screen_samples(8).await;
        m.click("Terminal").await;
        m.wait_line("kmscube's end", Duration::from_secs(120), |l| {
            l == "KMS-DONE"
        })
        .await;
        assert!(
            drawn.iter().collect::<std::collections::HashSet<_>>().len() > 4,
            "{kind}: kmscube drew nothing on the screen: {drawn:x?}"
        );
        let glmark = m
            .run(
                3,
                "sudo glmark2-es2-drm -b build:duration=5 -b texture:duration=5 2>&1 | grep -a 'glmark2 Score'",
                Duration::from_secs(900),
            )
            .await;
        let score: u32 = glmark
            .last()
            .and_then(|l| l.rsplit(' ').next())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        assert!(score > 0, "{kind}: glmark2: {glmark:?}");
        // Suspend while kmscube draws, and resume: it goes on drawing until its time is up (timeout's 124)
        m.line("clear; sudo timeout 60 kmscube > /tmp/kms2.log 2>&1; echo KMS2-DONE $?")
            .await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        m.click("Suspend").await;
        m.wait_status("Suspended", Duration::from_secs(300)).await;
        m.start().await;
        m.wait_status("Running", Duration::from_secs(120)).await;
        m.click("Screen").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.screenshot(&dir.join("kmscube-resumed.png")).await;
        let resumed = m.screen_samples(8).await;
        m.click("Terminal").await;
        let end = m
            .wait_line(
                "kmscube's end after the restore",
                Duration::from_secs(300),
                |l| l.starts_with("KMS2-DONE"),
            )
            .await;
        // (what the guest is doing once kmscube ended: tasks waiting in the kernel, the kernel's last words; each
        // line on its own, so that one that does not end does not hide the others; kept before anything is judged)
        m.line("echo PROBE-1; cat /proc/[0-9]*/stat 2>/dev/null | awk '$3 == \"D\" {print \"D\", $1, $2}'; echo PROBE-2")
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.line("sudo dmesg -t | tail -25; echo PROBE-3").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        m.keep("probe").await;
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        assert!(
            resumed
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 4,
            "{kind}: after the restore, kmscube drew nothing on the screen: {resumed:x?}"
        );
        assert_eq!(end, "KMS2-DONE 124", "{kind}: kmscube after the restore");
        let again = m
            .run(
                6,
                "sudo glmark2-es2-drm -b build:duration=3 2>&1 | grep -a 'glmark2 Score'",
                Duration::from_secs(900),
            )
            .await;
        assert!(
            again.last().is_some_and(|l| l.contains("Score")),
            "{kind}: glmark2 after the restore: {again:?}"
        );
        let log = m.log().await;
        std::fs::write(dir.join("log.txt"), &log).unwrap();
        let failed: Vec<&str> = log
            .lines()
            .filter(|l| {
                l.contains("failed to dispatch")
                    || l.contains("context error")
                    || l.contains("cannot be saved")
            })
            .collect();
        assert!(
            failed.is_empty(),
            "{kind}: the restored renderer: {failed:?}"
        );
        let differs: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("differs from WebGL's"))
            .collect();
        assert!(
            differs.is_empty(),
            "{kind}: the recorded GL state: {differs:?}"
        );
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
        eprintln!("{kind}: {}; glmark2 {score}", renderer[1]);
    }
}

/// A light machine's Vulkan (the virtio GPU's Venus, the machine tab's `vulkan` parameter), as `vulkan_draws` for the
/// PC machines: the kernel takes the device's blobs, context init and host visible region, Mesa's Venus
/// driver finds the renderer's device, vkdraw (built in the guest) draws the same pictures as with lavapipe, writes
/// them to files from mapped memory (the kernel's copy from a page of the host visible region), reads and writes
/// mapped memory at the speed of the guest's RAM (its blob placed in the region, in the engine's map) and uploads
/// 256 MiB through it, and vkcube turns on the screen through weston's GL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, the light kernels built, and takes long"]
async fn a_light_machine_runs_vulkan() {
    for (kind, system) in light() {
        let (_web, dir, m) = on_a_light_machine(
            kind,
            system,
            "light-vulkan",
            "mesa-vulkan-drivers vulkan-tools gcc libvulkan-dev weston seatd",
            &["vulkan", "venus-debug"],
        )
        .await;
        let features = m
            .run(
                3,
                "sudo dmesg -t | grep -aE '\\[drm\\] (features|number of cap sets)' | head -6",
                Duration::from_secs(300),
            )
            .await;
        let info = m
            .run(
                4,
                "sudo VN_DEBUG=init,result vulkaninfo --summary 2>&1 | grep -aE 'MESA-VIRTIO|deviceName|driverName|ERROR' | head -40",
                Duration::from_secs(900),
            )
            .await;
        m.upload("vkdraw.c", include_bytes!("../guest/vkdraw.c"))
            .await;
        let built = m
            .run(
                5,
                "cc -O1 -o vkdraw vkdraw.c -lvulkan -lm 2>&1 | tail -3; echo built $?",
                Duration::from_secs(600),
            )
            .await;
        let copies = m
            .run(
                6,
                "sudo ./vkdraw copies Venus v.rgba 2>&1 | tail -3; ./vkdraw copies llvmpipe l.rgba > /dev/null 2>&1; \
                 ./vkdraw compare l.rgba v.rgba",
                Duration::from_secs(900),
            )
            .await;
        let cube = m
            .run(
                7,
                "sudo ./vkdraw cube Venus vc.rgba 2>&1 | tail -3; ./vkdraw cube llvmpipe lc.rgba > /dev/null 2>&1; \
                 ./vkdraw compare lc.rgba vc.rgba",
                Duration::from_secs(900),
            )
            .await;
        let linear = m
            .run(
                8,
                "sudo ./vkdraw linear Venus vl.rgba 2>&1 | tail -3; ./vkdraw compare vc.rgba vl.rgba",
                Duration::from_secs(900),
            )
            .await;
        let window = m
            .run(
                9,
                "sudo ./vkdraw window Venus 2>&1 | tail -1; ./vkdraw window llvmpipe 2>/dev/null | tail -1",
                Duration::from_secs(600),
            )
            .await;
        let upload = m
            .run(
                10,
                "sudo ./vkdraw upload Venus 2>&1 | tail -1; ./vkdraw upload llvmpipe 2>/dev/null | tail -1",
                Duration::from_secs(1200),
            )
            .await;
        let weston = m
            .run(
                11,
                "sudo mkdir -p -m 700 /tmp/xdg; \
                 (sudo env XDG_RUNTIME_DIR=/tmp/xdg weston --backend=drm --renderer=gl --shell=kiosk \
                 > /tmp/weston.log 2>&1 &); sleep 30; sudo ls /tmp/xdg; grep -c 'dmabuf support' /tmp/weston.log",
                Duration::from_secs(300),
            )
            .await;
        m.line(
            "sudo env XDG_RUNTIME_DIR=/tmp/xdg WAYLAND_DISPLAY=wayland-1 VN_DEBUG=wsi timeout 600 \
             vkcube --wsi wayland --c 100000 > /tmp/vkcube.log 2>&1 &",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let first = m.screen_samples(16).await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        let second = m.screen_samples(16).await;
        let changed = first.iter().zip(&second).filter(|(a, b)| a != b).count();
        let colors = {
            let mut c = second.clone();
            c.sort_unstable();
            c.dedup();
            c.len()
        };
        let vkcube = m
            .run(
                12,
                "sudo tail -5 /tmp/vkcube.log; sudo pkill vkcube; echo stopped",
                Duration::from_secs(120),
            )
            .await;
        let log = m.log().await;
        std::fs::write(dir.join("log.txt"), &log).unwrap();
        eprintln!(
            "{kind}: the kernel: {features:?}\n{kind}: vulkaninfo: {info:?}\n{kind}: built: {built:?}\n{kind}: copies: {copies:?}\n{kind}: cube: {cube:?}\n{kind}: linear: {linear:?}\n{kind}: window: {window:?}\n{kind}: upload: {upload:?}\n{kind}: weston: {weston:?}\n{kind}: vkcube: {vkcube:?}, {changed} of 256 samples changed in 20 s, {colors} colours"
        );
        let kernel_ok = features
            .iter()
            .any(|l| l.contains("+resource_blob") && l.contains("+host_visible"))
            && features.iter().any(|l| l.contains("+context_init"));
        let device_ok = info.iter().any(|l| l.contains("Tidemark WebGPU"));
        let copies_ok = copies
            .iter()
            .any(|l| l.starts_with("differ 0 of 4096 max 0"));
        let cube_ok = cube.iter().any(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            w.len() == 8
                && w[0] == "differ"
                && w[1].parse::<u32>().is_ok_and(|n| n < 65536 / 200)
                && w[7].parse::<u32>().is_ok_and(|n| n > 65536 / 10)
        });
        let linear_ok = linear
            .iter()
            .any(|l| l.starts_with("differ 0 of 65536 max 0"));
        let screen_ok = changed > 20 && colors > 8;
        let window_ok = window
            .first()
            .and_then(|l| window_costs(l))
            .is_some_and(|(w, r)| w < 200 && r < 200);
        let upload_ok = upload
            .first()
            .is_some_and(|l| l.starts_with("upload:") && l.ends_with("same"));
        keep_on_failure(
            kernel_ok
                && device_ok
                && copies_ok
                && cube_ok
                && linear_ok
                && screen_ok
                && window_ok
                && upload_ok,
            &dir,
        )
        .await;
        assert!(
            kernel_ok,
            "{kind}: the kernel's view of the GPU: {features:?}"
        );
        assert!(device_ok, "{kind}: vulkaninfo: {info:?}");
        assert!(copies_ok, "{kind}: clears and copies: {built:?} {copies:?}");
        assert!(cube_ok, "{kind}: the cube: {cube:?}");
        assert!(linear_ok, "{kind}: the linear image: {linear:?}");
        assert!(window_ok, "{kind}: mapped memory's cost: {window:?}");
        assert!(upload_ok, "{kind}: the upload: {upload:?}");
        assert!(
            screen_ok,
            "{kind}: vkcube on the screen: {changed} samples changed, {colors} colours; {weston:?} {vkcube:?}"
        );
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, and takes long"]
async fn a_cloud_machine_works() {
    for kind in kinds() {
        let (uname, image, _) = machine(&kind);
        let (web, dir) = browser("cloud", &kind).await;
        let name = format!("cloud-{kind}");
        let id = web
            .create(&NewMachine {
                card: "From a cloud image",
                image: &images().join(image),
                name: &name,
                kind: &kind,
                display: "Serial terminal only",
                password: Some(PASSWORD),
                size: None,
                cpus: None,
                user_data: None,
            })
            .await;
        let m = web.open_machine(&id, &dir).await;
        let t = Instant::now();
        m.start().await;
        // (the prompt may be followed by cloud-init's last lines)
        m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
            l.contains(" login:")
        })
        .await;
        let to_login = t.elapsed();
        m.login("alice", PASSWORD).await;

        // the same answers as natively
        let answers = m
            .run(
                1,
                "uname -m; cloud-init status; nproc; \
                 python3 -c 'import hashlib; print(hashlib.sha256(b\"tidemark\").hexdigest())'",
                Duration::from_secs(300),
            )
            .await;
        m.expect(
            &format!("{kind}: the guest's answers"),
            answers,
            [uname, "status: done", "2", SHA],
        )
        .await;

        // the internet through the relay
        let net = m
            .run(
                2,
                "getent hosts deb.debian.org > /dev/null && echo DNS-OK; \
                 sudo apt-get update -qq > /dev/null 2>&1 && echo APT-OK; \
                 sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq sl > /dev/null 2>&1; \
                 dpkg-query -W -f '${Status}\\n' sl",
                Duration::from_secs(1200),
            )
            .await;
        m.expect(
            &format!("{kind}: the network"),
            net,
            ["DNS-OK", "APT-OK", "install ok installed"],
        )
        .await;

        // both processors at once: a shared counter under a lock, a parallel build faster than a serial one
        let counter = m
            .run(
                3,
                "printf 'import multiprocessing as m\\ndef w(v):\\n    for _ in range(20000):\\n        with \
                 v.get_lock():\\n            v.value += 1\\nif __name__ == \"__main__\":\\n    v = m.Value(\"i\", 0)\\n    \
                 ps = [m.Process(target=w, args=(v,)) for _ in range(2)]\\n    [p.start() for p in ps]\\n    \
                 [p.join() for p in ps]\\n    print(\"counter\", v.value)\\n' > /tmp/count.py; python3 /tmp/count.py",
                Duration::from_secs(600),
            )
            .await;
        m.expect(
            &format!("{kind}: the shared counter"),
            counter,
            ["counter 40000"],
        )
        .await;
        let build = m
            .run(
                4,
                "cp -r /usr/lib/python3.13 /tmp/py; for j in 1 2; do \
                 find /tmp/py -name __pycache__ -prune -exec rm -rf {} +; s=$(date +%s%N); \
                 python3 -m compileall -q -j $j /tmp/py > /dev/null 2>&1; echo J$j $? $(( ($(date +%s%N) - s) / 1000000 )); \
                 done",
                Duration::from_secs(1800),
            )
            .await;
        let ms = |k: usize| -> u64 {
            let f: Vec<&str> = build[k].split(' ').collect();
            assert_eq!(f[1], "0", "{kind}: the build {k} failed: {build:?}");
            f[2].parse().unwrap()
        };
        let (serial, parallel) = (ms(0), ms(1));
        assert!(
            parallel < serial * 9 / 10,
            "{kind}: two processors build no faster than one ({serial} ms, {parallel} ms)"
        );

        // Suspend and resume
        m.click("Suspend").await;
        m.wait_status("Suspended", Duration::from_secs(300)).await;
        m.start().await;
        m.line("").await;
        let resumed = m.run(5, "echo RESUMED", Duration::from_secs(120)).await;
        m.expect(&format!("{kind}: after resuming"), resumed, ["RESUMED"])
            .await;

        m.screenshot(&dir.join("end.png")).await;
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
        eprintln!(
            "{kind}: login prompt after {:.0} s; build {serial} ms on one processor, {parallel} ms on two",
            to_login.as_secs_f64()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES) and the dev server, and takes long"]
async fn an_iso_boots() {
    for kind in kinds() {
        let (_, _, iso) = machine(&kind);
        let (web, dir) = browser("iso", &kind).await;
        let name = format!("iso-{kind}");
        let id = web
            .create(&NewMachine {
                card: "Install from an ISO",
                image: &images().join(iso),
                name: &name,
                kind: &kind,
                display: "Serial terminal only",
                password: None,
                size: None,
                cpus: None,
                user_data: None,
            })
            .await;
        let m = web.open_machine(&id, &dir).await;
        m.start().await;
        // (the firmware says what it boots on the serial port: the CD/DVD drive; RISC-V's, EDK2's RiscVVirtQemu, says
        // nothing when a boot succeeds, and the installer's own menu, which only the CD has, says it)
        let line = m
            .wait_line(
                "the firmware to boot the CD/DVD",
                Duration::from_secs(600),
                |l| {
                    (l.contains("BdsDxe: starting") && l.contains("DVD"))
                        || l.contains("installer menu")
                },
            )
            .await;
        m.screenshot(&dir.join("boot.png")).await;
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        m.power_off().await;
        eprintln!("{kind}: {line}");
    }
}

/// The dialog's sizes (Small 2 GiB, Medium 4 GiB, Large 8 GiB; one machine each, from the cloud image): each boots to
/// its login prompt and the guest sees its memory, past 4 GiB too (the guest's memory is 64-bit);
/// the screen shows what the firmware writes as it boots (on x86 the standard VGA's frame buffer, which follows the
/// guest's RAM in the VM's memory: past 8 GiB on the largest; the cloud kernel then leaves the screen in text mode).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, and takes long"]
async fn sizes_boot() {
    for kind in kinds() {
        let (_, image, _) = machine(&kind);
        for (size, mib) in [("Small", 2048u64), ("Medium", 4096), ("Large", 8192)] {
            let (web, dir) = browser(&format!("size-{}", size.to_lowercase()), &kind).await;
            let name = format!("{}-{kind}", size.to_lowercase());
            let id = web
                .create(&NewMachine {
                    card: "From a cloud image",
                    image: &images().join(image),
                    name: &name,
                    kind: &kind,
                    display: if kind == "x86_64-q35" {
                        "Standard VGA"
                    } else {
                        "VirtIO-GPU"
                    },
                    password: Some(PASSWORD),
                    size: Some(size),
                    cpus: None,
                    user_data: None,
                })
                .await;
            let m = web.open_machine(&id, &dir).await;
            m.click("Terminal").await;
            let t = Instant::now();
            m.start().await;
            // the firmware draws on the screen while it boots (its boot manager says so on the serial port: x86's
            // and AArch64's which option it starts, RISC-V's, EDK2's RiscVVirtQemu, its banner and the countdown)
            m.wait_line("the firmware to boot", Duration::from_secs(600), |l| {
                l.contains("BdsDxe: starting") || l.contains("EDK2 firmware version")
            })
            .await;
            let mut lit = false;
            for _ in 0..40 {
                lit = m.screen_lit().await;
                if lit {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            m.screenshot(&dir.join("screen.png")).await;
            m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
                l.contains(" login:")
            })
            .await;
            let to_login = t.elapsed();
            m.login("alice", PASSWORD).await;
            // the memory the guest has (MemTotal leaves out what the kernel took for itself: within 10% of the size),
            // and that it uses the top of it: a file of 40% of it in memory (/dev/shm holds up to half; a random line
            // over and over, written and hashed fast enough in emulation), read back whole
            let answers = m
                .run(
                    1,
                    "awk '/MemTotal/ {print int($2 / 1024)}' /proc/meminfo; \
                     n=$(awk '/MemTotal/ {print int($2 * 0.4 / 1024)}' /proc/meminfo); \
                     yes \"$(head -c 48 /dev/urandom | base64 -w0)\" | head -c ${n}M | tee /dev/shm/big \
                     | md5sum | cut -c1-16; md5sum /dev/shm/big | cut -c1-16; rm /dev/shm/big",
                    Duration::from_secs(3600),
                )
                .await;
            std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
            let total: u64 = answers
                .first()
                .and_then(|l| l.trim().parse().ok())
                .unwrap_or(0);
            let same = answers.len() >= 3 && answers[1] == answers[2] && answers[1].len() == 16;
            let ok = total > mib * 9 / 10 && total <= mib && same && lit;
            keep_on_failure(ok, &dir).await;
            assert!(
                ok,
                "{kind} {size}: the guest's memory: {answers:?}; the screen shows something: {lit}"
            );
            m.line("sudo poweroff").await;
            m.wait_status("Stopped", Duration::from_secs(300)).await;
            eprintln!(
                "{kind} {size}: login prompt after {:.0} s; MemTotal {total} MiB",
                to_login.as_secs_f64()
            );
        }
    }
}

/// With `TM_BROWSER_KEEP` set, a failed check leaves the machine running for an hour before the test fails (its
/// browser's profile is `dir/profile`: DevToolsActivePort there), to look into it.
async fn keep_on_failure(ok: bool, dir: &std::path::Path) {
    if !ok && std::env::var_os("TM_BROWSER_KEEP").is_some() {
        eprintln!(
            "kept running for an hour: {}",
            dir.join("profile").display()
        );
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// A machine of `kind` from the cloud image with a VirGL GPU, its tab opened with `parameters`, made to boot Debian's
/// generic kernel (the cloud kernel has no DRM; RISC-V's image is the generic one) with `packages` installed, logged in
/// again after the restart.
async fn on_the_generic_kernel(
    kind: &str,
    test: &str,
    packages: &str,
    parameters: &[&str],
) -> (Web, PathBuf, Machine) {
    let (_, image, _) = machine(kind);
    let kernel = match kind {
        "aarch64-virt" => "linux-image-arm64",
        "riscv64-virt" => "linux-image-riscv64",
        _ => "linux-image-amd64",
    };
    let (web, dir) = browser(test, kind).await;
    let name = format!("{test}-{kind}");
    let id = web
        .create(&NewMachine {
            card: "From a cloud image",
            image: &images().join(image),
            name: &name,
            kind,
            display: "VirGL GPU",
            password: Some(PASSWORD),
            size: None,
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine_with(&id, &dir, parameters).await;
    m.click("Terminal").await;
    m.start().await;
    m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
        l.contains(" login:")
    })
    .await;
    m.login("alice", PASSWORD).await;
    let installed = m
        .run(
            1,
            &format!(
                "sudo apt-get update -qq > /dev/null 2>&1; \
                 sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq {kernel} {packages} \
                 > /dev/null 2>&1; echo installed $?"
            ),
            Duration::from_secs(2400),
        )
        .await;
    // (systemd's messages may come between: the line is there)
    assert!(
        installed.iter().any(|l| l == "installed 0"),
        "{kind}: installing: {installed:?}"
    );
    // the generic kernel as GRUB's default (RISC-V's is /boot/vmlinux-*, not compressed; its image has no cloud
    // kernel, and the generic one is the default already)
    let grub = m
        .run(
            2,
            "K=$(ls /boot/vmlinu[xz]-* | grep -v cloud | head -1); V=${K#/boot/vmlinu?-}; \
             sudo sed -i 's/^GRUB_DEFAULT=.*/GRUB_DEFAULT=saved/' /etc/default/grub; \
             sudo update-grub > /dev/null 2>&1; \
             sudo grub-set-default \"$(grep -o 'gnulinux-advanced-[0-9a-f-]*' /boot/grub/grub.cfg | head -1)>$(grep -o \"gnulinux-$V-advanced-[0-9a-f-]*\" /boot/grub/grub.cfg | head -1)\"; \
             echo default $V",
            Duration::from_secs(600),
        )
        .await;
    assert!(
        grub.last()
            .is_some_and(|l| l.starts_with("default ") && !l.contains("cloud")),
        "{kind}: {grub:?}"
    );
    m.line("sudo reboot").await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    m.wait_line(
        "the login prompt after the restart",
        Duration::from_secs(1800),
        |l| l.contains(" login:"),
    )
    .await;
    m.login("alice", PASSWORD).await;
    (web, dir, m)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, and takes long"]
async fn virgl_draws() {
    for kind in kinds() {
        // (the renderer's recorded GL state checked against WebGL's at each context switch)
        let (_web, dir, m) = on_the_generic_kernel(
            &kind,
            "virgl",
            "kmscube mesa-utils glmark2-es2-drm",
            &["virgl-check"],
        )
        .await;
        let renderer = m
            .run(
                3,
                "uname -r; ls /dev/dri | tr '\\n' ' '; echo; \
                 sudo eglinfo -B -p gbm 2>&1 | grep -m1 'OpenGL ES profile renderer'",
                Duration::from_secs(300),
            )
            .await;
        assert!(
            renderer.len() == 3 && renderer[1].contains("card0") && renderer[2].contains("virgl"),
            "{kind}: the GPU: {renderer:?}"
        );
        // kmscube on the screen: a screenshot while it draws
        m.line("clear; sudo timeout 20 kmscube > /tmp/kms.log 2>&1; echo KMS-DONE")
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.click("Screen").await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        m.screenshot(&dir.join("kmscube.png")).await;
        m.click("Terminal").await;
        m.wait_line("kmscube's end", Duration::from_secs(120), |l| {
            l == "KMS-DONE"
        })
        .await;
        let glmark = m
            .run(
                4,
                "sudo glmark2-es2-drm -b build:duration=5 -b texture:duration=5 2>&1 | grep -a 'glmark2 Score'",
                Duration::from_secs(900),
            )
            .await;
        let score: u32 = glmark
            .last()
            .and_then(|l| l.rsplit(' ').next())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        assert!(score > 0, "{kind}: glmark2: {glmark:?}");
        // Suspend while kmscube draws, and resume: it goes on drawing until its time is up (timeout's 124)
        m.line("clear; sudo timeout 60 kmscube > /tmp/kms2.log 2>&1; echo KMS2-DONE $?")
            .await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        m.click("Suspend").await;
        m.wait_status("Suspended", Duration::from_secs(300)).await;
        m.start().await;
        m.wait_status("Running", Duration::from_secs(120)).await;
        m.click("Screen").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.screenshot(&dir.join("kmscube-resumed.png")).await;
        let resumed = m.screen_samples(8).await;
        m.click("Terminal").await;
        let end = m
            .wait_line(
                "kmscube's end after the restore",
                Duration::from_secs(300),
                |l| l.starts_with("KMS2-DONE"),
            )
            .await;
        // (what the guest is doing once kmscube ended: tasks waiting in the kernel, the kernel's last words; each
        // line on its own, so that one that does not end does not hide the others; kept before anything is judged)
        m.line("echo PROBE-1; cat /proc/[0-9]*/stat 2>/dev/null | awk '$3 == \"D\" {print \"D\", $1, $2}'; echo PROBE-2")
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        m.line("sudo dmesg -t | tail -25; echo PROBE-3").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        m.keep("probe").await;
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        assert!(
            resumed
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 4,
            "{kind}: after the restore, kmscube drew nothing on the screen: {resumed:x?}"
        );
        assert_eq!(end, "KMS2-DONE 124", "{kind}: kmscube after the restore");
        let log = m.log().await;
        std::fs::write(dir.join("log.txt"), &log).unwrap();
        let failed: Vec<&str> = log
            .lines()
            .filter(|l| {
                l.contains("failed to dispatch")
                    || l.contains("context error")
                    || l.contains("cannot be saved")
            })
            .collect();
        assert!(
            failed.is_empty(),
            "{kind}: the restored renderer: {failed:?}"
        );
        let differs: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("differs from WebGL's"))
            .collect();
        assert!(
            differs.is_empty(),
            "{kind}: the recorded GL state: {differs:?}"
        );
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
        eprintln!("{kind}: {} {}; glmark2 {score}", renderer[0], renderer[2]);
    }
}

/// What one write and one read of mapped memory cost, in ns, from vkdraw's `window` line ("window: <n> writes <w> ns
/// each, <n> reads <r> ns each ...").
fn window_costs(line: &str) -> Option<(u32, u32)> {
    let w: Vec<&str> = line.split(' ').collect();
    let at = |k: usize| w.get(k).and_then(|v| v.parse().ok());
    (w.first() == Some(&"window:")).then_some(())?;
    Some((at(3)?, at(8)?))
}

/// The guest's Vulkan (the virtio GPU's Venus, the machine tab's `vulkan` parameter): the kernel takes the device's
/// blobs, context init and host visible region, Mesa's Venus driver finds the renderer's device (vulkaninfo), a small
/// program (`tests/guest/vkdraw.c`, built in the guest) draws the same pictures with it as with lavapipe (also into a
/// linear image, as a swapchain's), reads and writes mapped memory at the speed of the guest's RAM (it is placed at the
/// host visible region as RAM) and uploads 256 MiB through it, vkcube turns on the screen through
/// weston's GL, and vkmark gives a score.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the dev server and the relay, and takes long"]
async fn vulkan_draws() {
    for kind in kinds() {
        let (_web, dir, m) = on_the_generic_kernel(
            &kind,
            "vulkan",
            "mesa-vulkan-drivers vulkan-tools gcc libvulkan-dev weston seatd vkmark",
            // (the renderer's fibers in the log, for when it stalls)
            &["vulkan", "venus-debug"],
        )
        .await;
        // (all of it first, then the checks: a failure shows the whole picture)
        let features = m
            .run(
                3,
                // (without timestamps: lines that look like the kernel's own on the console are not a command's)
                "sudo dmesg -t | grep -aE '\\[drm\\] (features|number of cap sets)' | head -6",
                Duration::from_secs(300),
            )
            .await;
        let info = m
            .run(
                4,
                // (as root: the serial console's session has no seat, so no access to the render node)
                "sudo VN_DEBUG=init,result vulkaninfo --summary 2>&1 | grep -aE 'MESA-VIRTIO|deviceName|driverName|ERROR' | head -40",
                Duration::from_secs(900),
            )
            .await;
        m.upload("vkdraw.c", include_bytes!("../guest/vkdraw.c"))
            .await;
        let built = m
            .run(
                5,
                "cc -O1 -o vkdraw vkdraw.c -lvulkan -lm 2>&1 | tail -3; echo built $?",
                Duration::from_secs(600),
            )
            .await;
        let copies = m
            .run(
                6,
                "sudo ./vkdraw copies Venus v.rgba 2>&1 | tail -3; ./vkdraw copies llvmpipe l.rgba > /dev/null 2>&1; \
                 ./vkdraw compare l.rgba v.rgba",
                Duration::from_secs(900),
            )
            .await;
        let cube = m
            .run(
                7,
                "sudo ./vkdraw cube Venus vc.rgba 2>&1 | tail -3; ./vkdraw cube llvmpipe lc.rgba > /dev/null 2>&1; \
                 ./vkdraw compare lc.rgba vc.rgba",
                Duration::from_secs(900),
            )
            .await;
        let linear = m
            .run(
                8,
                "sudo ./vkdraw linear Venus vl.rgba 2>&1 | tail -3; ./vkdraw compare vc.rgba vl.rgba",
                Duration::from_secs(900),
            )
            .await;
        // what an access of mapped host visible memory costs: with Venus the blob placed at the region as RAM (the
        // VM's memory), with lavapipe the guest's own memory
        let window = m
            .run(
                12,
                "sudo ./vkdraw window Venus 2>&1 | tail -1; ./vkdraw window llvmpipe 2>/dev/null | tail -1",
                Duration::from_secs(600),
            )
            .await;
        // a large upload through mapped memory (256 MiB), and back
        let upload = m
            .run(
                13,
                "sudo ./vkdraw upload Venus 2>&1 | tail -1; ./vkdraw upload llvmpipe 2>/dev/null | tail -1",
                Duration::from_secs(1200),
            )
            .await;
        // on the screen: vkcube through weston, whose GL (the OpenGL renderer) imports the swapchain's images (the
        // OpenGL renderer reads them from the Vulkan renderer's memory); seatd gives weston its seat
        let weston = m
            .run(
                9,
                "sudo mkdir -p -m 700 /tmp/xdg; \
                 (sudo env XDG_RUNTIME_DIR=/tmp/xdg weston --backend=drm --renderer=gl --shell=kiosk \
                 > /tmp/weston.log 2>&1 &); sleep 30; sudo ls /tmp/xdg; grep -c 'dmabuf support' /tmp/weston.log",
                Duration::from_secs(300),
            )
            .await;
        let started = std::time::Instant::now();
        m.line(
            "sudo env XDG_RUNTIME_DIR=/tmp/xdg WAYLAND_DISPLAY=wayland-1 VN_DEBUG=wsi timeout 600 \
             vkcube --wsi wayland --c 100000 > /tmp/vkcube.log 2>&1 &",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let first = m.screen_samples(16).await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        let second = m.screen_samples(16).await;
        let changed = first.iter().zip(&second).filter(|(a, b)| a != b).count();
        let colors = {
            let mut c = second.clone();
            c.sort_unstable();
            c.dedup();
            c.len()
        };
        let vkcube = m
            .run(
                10,
                "sudo tail -5 /tmp/vkcube.log; sudo pkill vkcube; echo stopped",
                Duration::from_secs(120),
            )
            .await;
        // vkmark's scenes on weston, briefly
        let vkmark = m
            .run(
                11,
                "sudo env XDG_RUNTIME_DIR=/tmp/xdg WAYLAND_DISPLAY=wayland-1 timeout 1200 vkmark --winsys wayland \
                 -b vertex:duration=5 -b texture:duration=5 -b cube:duration=5 -b shading:duration=5 \
                 -b clear:duration=5 2>&1 | grep -aoE '\\[[a-z]+\\].*FPS: [0-9]+|vkmark Score: [0-9]+|Error.*'",
                Duration::from_secs(1500),
            )
            .await;
        let score: u32 = vkmark
            .iter()
            .find_map(|l| l.strip_prefix("vkmark Score: "))
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0);
        eprintln!(
            "{kind}: vkcube on the screen: {changed} of 256 samples changed in 20 s, {colors} colours ({:?} since it \
             started)",
            started.elapsed(),
        );
        let log = m.log().await;
        std::fs::write(dir.join("log.txt"), &log).unwrap();
        eprintln!(
            "{kind}: the kernel: {features:?}\n{kind}: vulkaninfo: {info:?}\n{kind}: built: {built:?}\n{kind}: copies: {copies:?}\n{kind}: cube: {cube:?}\n{kind}: linear: {linear:?}\n{kind}: weston: {weston:?}\n{kind}: vkcube: {vkcube:?}\n{kind}: vkmark: {vkmark:?}\n{kind}: window: {window:?}\n{kind}: upload: {upload:?}"
        );
        let kernel_ok = features
            .iter()
            .any(|l| l.contains("+resource_blob") && l.contains("+host_visible"))
            && features.iter().any(|l| l.contains("+context_init"));
        let device_ok = info.iter().any(|l| l.contains("Tidemark WebGPU"));
        let copies_ok = copies
            .iter()
            .any(|l| l.starts_with("differ 0 of 4096 max 0"));
        // (another GPU: edges differ a little; most of the picture is drawn, and the same)
        let cube_ok = cube.iter().any(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            w.len() == 8
                && w[0] == "differ"
                && w[1].parse::<u32>().is_ok_and(|n| n < 65536 / 200)
                && w[7].parse::<u32>().is_ok_and(|n| n > 65536 / 10)
        });
        let linear_ok = linear
            .iter()
            .any(|l| l.starts_with("differ 0 of 65536 max 0"));
        // (the cube turns: much of the middle of the screen changes, in many colours)
        let screen_ok = changed > 20 && colors > 8;
        // mapped memory at the speed of the guest's RAM (an access the device served cost 700 to 1,700 ns), and the
        // upload back whole
        let window_ok = window
            .first()
            .and_then(|l| window_costs(l))
            .is_some_and(|(w, r)| w < 200 && r < 200);
        let upload_ok = upload
            .first()
            .is_some_and(|l| l.starts_with("upload:") && l.ends_with("same"));
        keep_on_failure(
            kernel_ok
                && device_ok
                && copies_ok
                && cube_ok
                && linear_ok
                && screen_ok
                && score > 0
                && window_ok
                && upload_ok,
            &dir,
        )
        .await;
        assert!(
            kernel_ok,
            "{kind}: the kernel's view of the GPU: {features:?}"
        );
        assert!(device_ok, "{kind}: vulkaninfo: {info:?}");
        assert!(copies_ok, "{kind}: clears and copies: {built:?} {copies:?}");
        assert!(cube_ok, "{kind}: the cube: {cube:?}");
        assert!(linear_ok, "{kind}: the linear image: {linear:?}");
        assert!(score > 0, "{kind}: vkmark: {vkmark:?}");
        assert!(window_ok, "{kind}: mapped memory's cost: {window:?}");
        assert!(upload_ok, "{kind}: the upload: {upload:?}");
        assert!(
            screen_ok,
            "{kind}: vkcube on the screen: {changed} samples changed, {colors} colours; {weston:?} {vkcube:?}"
        );
        m.line("sudo poweroff").await;
        m.wait_status("Stopped", Duration::from_secs(300)).await;
    }
}

/// One of the four builds that measure the speed, in its disk image (its script is in each, at /root/w): the image, the processors, what the run needs in its
/// environment (after `. /root/.tmenv`), the run, and the command whose output shows the run did what it does natively,
/// with that output.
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
        // (rich's tests; 8 fail with the image's pygments, natively too: the run is the workload)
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

/// Base64 (RFC 4648, with padding) of `b`.
fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &x)| n | (x as u32) << (16 - 8 * i));
        for i in 0..4 {
            s.push(if i <= c.len() {
                A[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    s
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an unattended Ubuntu install image (TM_UBUNTU_ISO) and the dev server, and takes long"]
async fn ubuntu_install() {
    // an Ubuntu server image made to install unattended and power off (its GRUB boots `autoinstall` with the serial
    // console, its media holds autoinstall.yaml: offline, no updates)
    let iso = PathBuf::from(
        std::env::var("TM_UBUNTU_ISO").expect("TM_UBUNTU_ISO: the unattended install image"),
    );
    let (web, dir) = browser("ubuntu", "x86_64-q35").await;
    let id = web
        .create(&NewMachine {
            card: "Install from an ISO",
            image: &iso,
            name: "ubuntu",
            kind: "x86_64-q35",
            display: "Serial terminal only",
            password: None,
            size: Some("Medium"),
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine(&id, &dir).await;
    let t = Instant::now();
    m.start().await;
    m.wait_status("Stopped", Duration::from_secs(6 * 3600))
        .await;
    let took = t.elapsed().as_secs();
    std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
    let console = m.terminal().await;
    println!(
        "installed and powered off after {took} s; the console's end: {:?}",
        &console[console.len().saturating_sub(5)..]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an installed Omarchy's disk (TM_OMARCHY) and the dev server, and takes long"]
async fn omarchy_desktop() {
    // the disk, its passphrase and its user's password (TM_OMARCHY_PASSWORD), and the display ("VirGL GPU" unless
    // TM_OMARCHY_DISPLAY says another)
    let disk = PathBuf::from(
        std::env::var("TM_OMARCHY").expect("TM_OMARCHY: an installed Omarchy's disk"),
    );
    let password = std::env::var("TM_OMARCHY_PASSWORD").expect("TM_OMARCHY_PASSWORD");
    let display = env_or("TM_OMARCHY_DISPLAY", "VirGL GPU");
    let (web, dir) = browser("omarchy", "x86_64-q35").await;
    let id = web
        .create(&NewMachine {
            card: "From an existing disk",
            image: &disk,
            name: "omarchy",
            kind: "x86_64-q35",
            display: &display,
            password: None,
            size: Some("Medium"),
            cpus: None,
            user_data: None,
        })
        .await;
    let m = web.open_machine(&id, &dir).await;
    let t = Instant::now();
    m.start().await;
    m.wait_line("the passphrase's prompt", Duration::from_secs(1800), |l| {
        l.contains("password is required")
    })
    .await;
    let prompt = t.elapsed().as_secs();
    tokio::time::sleep(Duration::from_secs(5)).await;
    m.keys(&format!("{password}\n")).await;
    let t = Instant::now();
    // the desktop: the wallpaper on the screen (a large picture)
    let shot = dir.join("screen.png");
    loop {
        m.screenshot(&shot).await;
        if std::fs::metadata(&shot).unwrap().len() > 300_000 {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(3600),
            "no desktop: {:?}",
            m.terminal().await
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let desktop = t.elapsed().as_secs();
    std::fs::copy(&shot, dir.join("desktop.png")).unwrap();
    println!("passphrase's prompt after {prompt} s; the desktop {desktop} s after the passphrase");
    // logged in on the serial console: Hyprland's renderer, and how long opening a terminal window takes (from its
    // start to Hyprland having it), three times, the screen unlocked
    tokio::time::sleep(Duration::from_secs(60)).await;
    m.click("Terminal").await;
    m.line("").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    m.line("aiueo").await;
    let t = Instant::now();
    while !m
        .terminal()
        .await
        .last()
        .is_some_and(|l| l.contains("Password:"))
        && t.elapsed() < Duration::from_secs(60)
    {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    m.line(&password).await;
    let t = Instant::now();
    while !m.terminal().await.last().is_some_and(|l| l.contains('❯')) {
        assert!(
            t.elapsed() < Duration::from_secs(120),
            "no shell: {:?}",
            m.terminal().await
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    m.click("Screen").await;
    m.keys(&format!("{password}\n")).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    m.click("Terminal").await;
    let opened = m
        .run(
            1,
            "export HYPRLAND_INSTANCE_SIGNATURE=$(command ls -1 /run/user/1000/hypr/ | head -1); \
             grep -h 'Renderer:' /run/user/1000/hypr/*/hyprland.log | head -1; \
             for i in 1 2 3; do s=$(date +%s%N); WAYLAND_DISPLAY=wayland-1 setsid foot >/dev/null 2>&1 & \
             while [ $(hyprctl clients | grep -c ^Window) -lt 1 ]; do sleep 0.1; done; e=$(date +%s%N); \
             echo OPEN $i $(( (e - s) / 1000000 )) ms; sleep 5; pkill -x foot; \
             while [ $(hyprctl clients | grep -c ^Window) -gt 0 ]; do sleep 0.1; done; sleep 10; done",
            Duration::from_secs(1800),
        )
        .await;
    for l in &opened {
        println!("{l}");
    }
    // then nobody touches it for ten minutes (the tab's memory is watched from outside)
    tokio::time::sleep(Duration::from_secs(600)).await;
    m.click("Screen").await;
    m.screenshot(&dir.join("after.png")).await;
    std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
    assert!(
        opened.iter().filter(|l| l.starts_with("OPEN ")).count() == 3,
        "{opened:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the images (TM_IMAGES), the program (TM_BENCH) and the dev server"]
async fn basic_operations() {
    let program = std::fs::read(std::env::var("TM_BENCH").expect("TM_BENCH: the program")).unwrap();
    let user_data = format!(
        "#cloud-config\nusers:\n  - name: alice\n    sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n    shell: /bin/bash\n    \
         lock_passwd: false\n    plain_text_passwd: \"{PASSWORD}\"\nwrite_files:\n  - path: /usr/local/bin/tmbench\n    \
         permissions: \"0755\"\n    encoding: b64\n    content: {}\n",
        base64(&program)
    );
    let (web, dir) = browser("basic", "x86_64-q35").await;
    let id = web
        .create(&NewMachine {
            card: "From a cloud image",
            image: &images().join("debian-13-genericcloud-amd64.qcow2"),
            name: "basic",
            kind: "x86_64-q35",
            display: "Serial terminal only",
            password: Some(PASSWORD),
            size: None,
            cpus: None,
            user_data: Some(&user_data),
        })
        .await;
    let m = web.open_machine(&id, &dir).await;
    let t = Instant::now();
    m.start().await;
    m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
        l.contains(" login:")
    })
    .await;
    let booted = t.elapsed().as_secs();
    m.login("alice", PASSWORD).await;
    m.line("sudo -i").await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    // (the machine settles: cloud-init's last stage, the timers of the first boot)
    let t = Instant::now();
    let lines = m
        .run(
            1,
            "sleep 60; /usr/local/bin/tmbench",
            Duration::from_secs(3600),
        )
        .await;
    let took = t.elapsed().as_secs() - 60;
    // (TM_BASIC_IDLE: then nobody touches it for that many seconds, its memory watched from outside)
    if let Ok(idle) = std::env::var("TM_BASIC_IDLE") {
        tokio::time::sleep(Duration::from_secs(
            idle.parse().expect("TM_BASIC_IDLE: seconds"),
        ))
        .await;
    }
    std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
    let results: Vec<&String> = lines.iter().filter(|l| l.starts_with("TMB ")).collect();
    println!("login prompt after {booted} s; the program took {took} s");
    for r in &results {
        println!("{r}");
    }
    assert!(results.iter().any(|l| *l == "TMB done"), "{lines:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the workloads' disk images (TM_WORKLOADS) and the dev server, and takes long"]
async fn four_workloads() {
    let images =
        PathBuf::from(std::env::var("TM_WORKLOADS").expect("TM_WORKLOADS: the workloads' images"));
    let only = env_or("TM_WORKLOADS_ONLY", "python,rust,node,go");
    for w in WORKLOADS
        .iter()
        .filter(|w| only.split(',').any(|o| o.trim() == w.name))
    {
        let (web, dir) = browser("workload", w.name).await;
        let name = format!("workload-{}", w.name);
        let t = Instant::now();
        let id = web
            .create(&NewMachine {
                card: "From a cloud image",
                image: &images.join(w.image),
                name: &name,
                kind: "x86_64-q35",
                display: "Serial terminal only",
                password: Some(PASSWORD),
                size: None,
                cpus: Some(w.cpus),
                user_data: None,
            })
            .await;
        let imported = t.elapsed().as_secs();
        let m = web.open_machine(&id, &dir).await;
        let t = Instant::now();
        m.start().await;
        m.wait_line("the login prompt", Duration::from_secs(1800), |l| {
            l.contains(" login:")
        })
        .await;
        let booted = t.elapsed().as_secs();
        m.login("alice", PASSWORD).await;
        // (as root, as the workloads were made: the image's default user keeps its sudo without a password)
        m.line("sudo -i").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let prepared = m
            .run(
                1,
                &format!(
                    ". /root/.tmenv; export W=/root/w HOME=/root {}; /root/w/workloads.sh {} prepare; sync; \
                     echo prepared $?",
                    w.env, w.name
                ),
                Duration::from_secs(1800),
            )
            .await;
        assert!(
            prepared.iter().any(|l| l == "prepared 0"),
            "{}: preparing: {prepared:?}",
            w.name
        );
        let ran = m
            .run(
                2,
                &format!(
                    "s=$(date +%s%N); {}; rc=$?; e=$(date +%s%N); echo \"RESULT rc=$rc wall_ms=$(( (e - s) / 1000000 ))\"",
                    w.run
                ),
                Duration::from_secs(4 * 3600),
            )
            .await;
        let result = ran
            .iter()
            .find(|l| l.starts_with("RESULT "))
            .unwrap_or_else(|| panic!("{}: no result: {ran:?}", w.name))
            .clone();
        let checked = m.run(3, w.check, Duration::from_secs(600)).await;
        // (with TM_WORKLOADS_TWICE: the same build again, on what the first run translated)
        let again = if std::env::var_os("TM_WORKLOADS_TWICE").is_some() {
            let prepared = m
                .run(
                    4,
                    &format!(
                        ". /root/.tmenv; export W=/root/w HOME=/root {}; /root/w/workloads.sh {} prepare; sync; \
                         echo prepared $?",
                        w.env, w.name
                    ),
                    Duration::from_secs(1800),
                )
                .await;
            assert!(
                prepared.iter().any(|l| l == "prepared 0"),
                "{}: preparing again: {prepared:?}",
                w.name
            );
            let ran = m
                .run(
                    5,
                    &format!(
                        "s=$(date +%s%N); {}; rc=$?; e=$(date +%s%N); echo \"RESULT rc=$rc wall_ms=$(( (e - s) / 1000000 ))\"",
                        w.run
                    ),
                    Duration::from_secs(4 * 3600),
                )
                .await;
            ran.iter()
                .find(|l| l.starts_with("RESULT "))
                .map(|r| format!("; again: {r}"))
                .unwrap_or_else(|| format!("; again: no result: {ran:?}"))
        } else {
            String::new()
        };
        std::fs::write(dir.join("log.txt"), m.log().await).unwrap();
        println!(
            "{}: {} processors; imported in {imported} s, login prompt after {booted} s; {result}; {checked:?}{again}",
            w.name, w.cpus
        );
        // (pytest ends with 1 when tests fail, as 8 do natively too)
        let rc_ok = if w.name == "python" { "rc=1 " } else { "rc=0 " };
        m.expect(
            &format!("{}: the run's exit status", w.name),
            result.contains(rc_ok),
            true,
        )
        .await;
        m.expect(
            &format!("{}: the output is the native one", w.name),
            checked.iter().any(|l| l.contains(w.want)),
            true,
        )
        .await;
    }
}
