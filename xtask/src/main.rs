//! The one entry point for the project's tasks: `cargo xtask <command>`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod virgl;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("wasm") => wasm(),
        Some("firmware") => firmware(std::env::args().nth(2).as_deref()),
        Some("virgl") => virgl::virgl(),
        None | Some("help" | "-h" | "--help") => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown command: {other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    eprintln!(
        "usage: cargo xtask <command>\n\n\
         commands:\n  \
         wasm       build the VM's wasm modules (crates/wasm) into packages/webui/public/tidemark.wasm (x86-64)\n             \
                    and tidemark-arm64.wasm\n  \
         firmware   build the UEFI firmware (EDK2's OVMF and ArmVirtQemu, with the tools of firmware/x86_64 and\n             \
         firmware/arm64) into packages/webui/public/firmware/ and firmware/arm64/; `firmware x86_64` or\n             \
         `firmware arm64` builds one\n  \
         virgl      build the guest's OpenGL renderer (virglrenderer, with Emscripten; both fetched) into\n             \
         packages/webui/public/virgl/"
    );
}

pub(crate) fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The VM as one wasm module on a shared memory, for the web UI to serve.
fn wasm() -> ExitCode {
    let root = root();
    // shared memory needs the atomics target feature in every crate, the standard library included
    let rustflags = [
        "-C target-feature=+atomics,+bulk-memory,+mutable-globals,+simd128",
        "-C link-arg=--shared-memory",
        "-C link-arg=--max-memory=4294967296",
        // every thread instantiates the module on the one memory, with its own stack and thread-local block
        "-C link-arg=--import-memory",
        "-C link-arg=--initial-memory=67108864",
        "-C link-arg=--export=__stack_pointer",
        "-C link-arg=--export=__wasm_init_tls",
        "-C link-arg=--export=__tls_size",
        "-C link-arg=--export=__tls_align",
        // where the allocator's first chunk ends: the page checks the guest OpenGL renderer's room is above it
        "-C link-arg=--export=__heap_end",
        // translated code is put into the module's own function table
        "-C link-arg=--export-table",
        "-C link-arg=--growable-table",
    ]
    .join(" ");
    // (served by the web UI as static files; built, never committed)
    let out = root.join("packages/webui/public");
    std::fs::create_dir_all(&out).expect("create packages/webui/public");
    // one module per instruction set: x86-64, then arm64 (the same crate with its `arm64` feature)
    for (features, name) in [
        (None, "tidemark.wasm"),
        (Some("arm64"), "tidemark-arm64.wasm"),
    ] {
        let mut cargo = Command::new("cargo");
        cargo.current_dir(&root).env("RUSTFLAGS", &rustflags).args([
            "build",
            "-Z",
            "build-std=std,panic_abort",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
            "-p",
            "tm-wasm",
            "--target-dir",
            "target/wasm",
        ]);
        if let Some(f) = features {
            cargo.args(["--features", f]);
        }
        let status = cargo.status().expect("run cargo");
        if !status.success() {
            eprintln!("the wasm build ({name}) failed");
            return ExitCode::FAILURE;
        }
        let built = root.join("target/wasm/wasm32-unknown-unknown/release/tm_wasm.wasm");
        std::fs::copy(&built, out.join(name)).expect("copy the module");
        println!(
            "packages/webui/public/{name}: {} bytes",
            std::fs::metadata(&built).unwrap().len()
        );
    }
    // the download module (TLS and the relay's protocol), for WASI: std's clock and randomness come from the page
    let status = Command::new("cargo")
        .current_dir(&root)
        .args([
            "build",
            "--target",
            "wasm32-wasip1",
            "--release",
            "-p",
            "tm-download-wasm",
            "--target-dir",
            "target/wasm",
        ])
        .status()
        .expect("run cargo");
    if !status.success() {
        eprintln!("the download module's build failed");
        return ExitCode::FAILURE;
    }
    let built = root.join("target/wasm/wasm32-wasip1/release/tm_download_wasm.wasm");
    std::fs::copy(&built, out.join("tidemark-download.wasm")).expect("copy the download module");
    println!(
        "packages/webui/public/tidemark-download.wasm: {} bytes",
        std::fs::metadata(&built).unwrap().len()
    );
    ExitCode::SUCCESS
}

/// The EDK2 commit the firmware is built from, unmodified: master of 2026-11-17, after
/// edk2-stable202608, for the fix of CVE-2026-97631 (PXE, critical; edk2 PR 13302) that no stable tag has yet.
const EDK2_COMMIT: &str = "556dcfb466e9f05affeaff881d738807f8156d3c";
const EDK2_WHAT: &str = "master of 2026-11-17, after edk2-stable202608";
/// The settings it is built with.
const EDK2_DEFINES: [&str; 4] = [
    // without SMM, EDK2 with Secure Boot stops instead of using the flash that keeps the variables; Secure Boot comes
    // with SMM (the variables' layout does not change, so stored variables stay usable)
    "SECURE_BOOT_ENABLE=FALSE",
    // the machine has no SMM (the CPU's SMI and RSM, SMRAM seen only in SMM, the chipset's TSEG): only the guest's own
    // Secure Boot would be weaker with it off, never the isolation from the browser and the host
    "SMM_REQUIRE=FALSE",
    // a TPM device, once there is one, is used without rebuilding the firmware; without one OVMF does nothing
    "TPM2_ENABLE=TRUE",
    // network boot is PXE only; HTTP boot can be turned on later by rebuilding (nothing stored depends on it)
    "NETWORK_HTTP_BOOT_ENABLE=FALSE",
];

/// The settings of the arm64 firmware: as the x86-64 one's where ArmVirtQemu has them (it has no SMM).
const EDK2_DEFINES_ARM64: [&str; 3] = [
    "SECURE_BOOT_ENABLE=FALSE",
    "TPM2_ENABLE=TRUE",
    "NETWORK_HTTP_BOOT_ENABLE=FALSE",
];

pub(crate) fn run(what: &str, cmd: &mut Command) -> bool {
    match cmd.status() {
        Ok(s) if s.success() => true,
        Ok(s) => {
            eprintln!("{what} failed ({s})");
            false
        }
        Err(e) => {
            eprintln!("{what}: {e}");
            false
        }
    }
}

/// EDK2's OVMF for the x86-64 machine: the code and the empty variable store, and the notices of what is in them.
/// What a firmware is built from and into.
struct FirmwareTarget {
    /// the instruction set's name here (`firmware/<name>`, the argument of `cargo xtask firmware`)
    name: &'static str,
    /// EDK2's: the architecture, the platform, its build directory
    arch: &'static str,
    platform: &'static str,
    build: &'static str,
    defines: &'static [&'static str],
    /// the built files (in the build's FV/) and where they go, below packages/webui/public/
    files: &'static [&'static str],
    out: &'static str,
    what: &'static str,
}

const FIRMWARE_TARGETS: [FirmwareTarget; 2] = [
    FirmwareTarget {
        name: "x86_64",
        arch: "X64",
        platform: "OvmfPkg/OvmfPkgX64.dsc",
        build: "OvmfX64",
        defines: &EDK2_DEFINES,
        files: &["OVMF_CODE.fd", "OVMF_VARS.fd"],
        out: "firmware",
        what: "The UEFI firmware of the x86-64 machine: EDK2's OvmfPkgX64",
    },
    FirmwareTarget {
        name: "arm64",
        arch: "AARCH64",
        platform: "ArmVirtPkg/ArmVirtQemu.dsc",
        build: "ArmVirtQemu-AArch64",
        defines: &EDK2_DEFINES_ARM64,
        files: &["QEMU_EFI.fd", "QEMU_VARS.fd"],
        out: "firmware/arm64",
        what: "The UEFI firmware of the arm64 machine: EDK2's ArmVirtQemu (AARCH64)",
    },
];

fn firmware(only: Option<&str>) -> ExitCode {
    let targets: Vec<&FirmwareTarget> = FIRMWARE_TARGETS
        .iter()
        .filter(|t| only.is_none_or(|o| o == t.name))
        .collect();
    if targets.is_empty() {
        eprintln!(
            "no firmware is called {}: x86_64 or arm64",
            only.unwrap_or("")
        );
        return ExitCode::FAILURE;
    }
    let root = root();
    let src = root
        .join("target/firmware")
        .join(format!("edk2-{}", &EDK2_COMMIT[..12]));
    if !src.join(".git").exists() {
        std::fs::create_dir_all(&src).expect("create target/firmware");
        // (the one commit and its submodules, without the history)
        let git = |args: &[&str]| {
            let mut c = Command::new("git");
            c.current_dir(&src).args(args);
            c
        };
        let fetched = run("fetching EDK2", &mut git(&["init", "--quiet"]))
            && run(
                "fetching EDK2",
                &mut git(&[
                    "fetch",
                    "--quiet",
                    "--depth=1",
                    "https://github.com/tianocore/edk2",
                    EDK2_COMMIT,
                ]),
            )
            && run(
                "fetching EDK2",
                &mut git(&["checkout", "--quiet", "FETCH_HEAD"]),
            )
            && run(
                "fetching EDK2's submodules",
                &mut git(&[
                    "submodule",
                    "update",
                    "--quiet",
                    "--init",
                    "--recursive",
                    "--depth=1",
                ]),
            );
        if !fetched {
            let _ = std::fs::remove_dir_all(&src);
            return ExitCode::FAILURE;
        }
    }
    let head = Command::new("git")
        .current_dir(&src)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("run git");
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if head != EDK2_COMMIT {
        eprintln!("{} is at {head}, not {EDK2_COMMIT}", src.display());
        return ExitCode::FAILURE;
    }
    for t in targets {
        let jobs = std::thread::available_parallelism().map_or(4, |n| n.get().min(4));
        let defines: String = t.defines.iter().map(|d| format!(" -D {d}")).collect();
        let script = format!(
            "set -eo pipefail\n\
             export WORKSPACE=\"$PWD\"\n\
             make -C BaseTools -j{jobs} >/dev/null\n\
             . ./edksetup.sh BaseTools >/dev/null\n\
             build -q -a {} -t GCC -b RELEASE -p {} -n {jobs}{defines}\n",
            t.arch, t.platform
        );
        let built = run(
            &format!("building {}", t.platform),
            Command::new("nix")
                .current_dir(&src)
                .arg("develop")
                .arg(format!(
                    "path:{}",
                    root.join("firmware").join(t.name).display()
                ))
                .args(["--command", "bash", "-c", &script]),
        );
        if !built {
            return ExitCode::FAILURE;
        }
        let build = src.join("Build").join(t.build).join("RELEASE_GCC");
        let out = root.join("packages/webui/public").join(t.out);
        // (the files are replaced in place, and only the stale ones removed: a development server that serves the
        // directory keeps seeing it)
        std::fs::create_dir_all(out.join("LICENSES")).expect("create the firmware's directory");
        for f in t.files {
            std::fs::copy(build.join("FV").join(f), out.join(f)).expect("copy the firmware");
        }
        if let Err(e) = notices(t, &src, &build, &out) {
            eprintln!("the notices: {e}");
            return ExitCode::FAILURE;
        }
        eprintln!(
            "{}: {}, NOTICE.txt, LICENSES/",
            out.display(),
            t.files.join(", ")
        );
    }
    ExitCode::SUCCESS
}

/// NOTICE.txt and LICENSES/: EDK2's license, and those of the code from other projects (EDK2's submodules) that went
/// into the firmware: a submodule counts when the library around it was built for the machine.
fn notices(t: &FirmwareTarget, src: &Path, build: &Path, out: &Path) -> std::io::Result<()> {
    let mut notice = format!(
        "{}, built unmodified from {EDK2_COMMIT}\n\
         ({EDK2_WHAT}), RELEASE, GCC, with{}.\n\nEDK2: BSD-2-Clause-Patent, LICENSES/edk2-License.txt\n",
        t.what,
        t.defines
            .iter()
            .map(|d| format!(" {d}"))
            .collect::<String>()
    );
    let mut written = vec!["edk2-License.txt".to_string()];
    std::fs::copy(
        src.join("License.txt"),
        out.join("LICENSES/edk2-License.txt"),
    )?;
    let modules = std::fs::read_to_string(src.join(".gitmodules"))?;
    for path in modules
        .lines()
        .filter_map(|l| l.trim().strip_prefix("path = "))
    {
        let path = path.trim();
        let library = Path::new(path).parent().unwrap_or(Path::new(path));
        if !build.join(t.arch).join(library).is_dir() {
            continue;
        }
        let dir = src.join(path);
        let mut files: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let upper = name.to_uppercase();
            // (or a file named after its license, as libfdt's BSD-2-Clause and GPL)
            if upper.starts_with("LICENSE")
                || upper.starts_with("COPYING")
                || upper.starts_with("NOTICE")
                || upper.starts_with("BSD-")
                || upper.starts_with("MIT")
                || upper == "GPL"
            {
                files.push(name);
            }
        }
        files.sort();
        let tag = path.replace('/', "_");
        let mut copied = Vec::new();
        for f in &files {
            let to = format!("{tag}-{f}");
            std::fs::copy(dir.join(f), out.join("LICENSES").join(&to))?;
            copied.push(format!("LICENSES/{to}"));
            written.push(to);
        }
        notice.push_str(&format!(
            "{path}: {}\n",
            if copied.is_empty() {
                "(no license file)".into()
            } else {
                copied.join(", ")
            }
        ));
    }
    for entry in std::fs::read_dir(out.join("LICENSES"))? {
        let entry = entry?;
        if !written.contains(&entry.file_name().to_string_lossy().into_owned()) {
            std::fs::remove_file(entry.path())?;
        }
    }
    std::fs::write(out.join("NOTICE.txt"), notice)
}
