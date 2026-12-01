//! `cargo xtask linux [isa]`: the Linux kernel for wasm, the kernel of the light machine, as
//! `third_party/linux/build.toml` says. Linux is fetched at a fixed commit into target/, our changes to its common
//! parts are applied (`third_party/linux/patches`), our architecture is linked into its tree (`arch/wasm`, and
//! `arch/wasm-abi` for the user programs' instruction sets), and the kernel is configured
//! (`third_party/linux/build.toml`'s base, the Debian kernel's configuration, with `arch/wasm/configs/<isa>_defconfig`
//! over it) and built with the clang and the wasm-ld on PATH (`nix develop` has them:
//! wasm-ld with third_party/llvm's change, which reads linker scripts). For each instruction set, two kernels, as the
//! engine's two modules: the kernel is compiled for wasm64 (the user programs' ABIs have a 64-bit `long`), for a
//! machine of more than 4 GiB as it is (`vmlinux-64.wasm`), and for a machine of at most 4 GiB turned by Binaryen into
//! one for a 32-bit memory (`vmlinux.wasm`): into `target/third_party/linux/<isa>/`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::Deserialize;

use crate::third_party::{apply, fetch};
use crate::{need, root, run};

#[derive(Deserialize)]
struct BuildFile {
    source: Source,
    /// the instruction sets built when none is named
    isas: Vec<String>,
    /// each instruction set's base configuration (a kernel's .config), under third_party/linux
    base: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Source {
    name: String,
    url: String,
    commit: String,
    about: String,
    patches: Vec<String>,
}

pub fn linux(only: Option<&str>) -> ExitCode {
    let root = root();
    let dir = root.join("third_party/linux");
    let text =
        std::fs::read_to_string(dir.join("build.toml")).expect("read third_party/linux/build.toml");
    let b: BuildFile = toml::from_str(&text).expect("third_party/linux/build.toml");
    let tools: Vec<String> = [
        "git", "make", "wasm-ld", "wasm-opt", "bc", "flex", "bison", "perl",
    ]
    .map(String::from)
    .to_vec();
    if !need("linux", "", &tools) {
        return ExitCode::FAILURE;
    }
    if !wasm_ld_reads_scripts() {
        eprintln!(
            "linux: the wasm-ld on PATH does not read linker scripts: it needs third_party/llvm's change \
             (`nix develop` has it)"
        );
        return ExitCode::FAILURE;
    }
    let src = root.join(format!(
        "target/third_party/{}-{}",
        b.source.name,
        &b.source.commit[..8]
    ));
    if !fetch(
        &format!("fetching Linux {}", b.source.about),
        &b.source.url,
        &b.source.commit,
        &src,
    ) {
        return ExitCode::FAILURE;
    }
    for p in &b.source.patches {
        if !apply(&src, &dir.join(p)) {
            return ExitCode::FAILURE;
        }
    }
    for (inside, ours) in [("arch/wasm", "arch/wasm"), ("arch/wasm-abi", "abi")] {
        if let Err(e) = link(&src.join(inside), &dir.join(ours)) {
            eprintln!("linux: linking {ours} into the tree as {inside}: {e}");
            return ExitCode::FAILURE;
        }
    }
    let isas: Vec<String> = match only {
        Some(isa) => vec![isa.to_string()],
        None => b.isas.clone(),
    };
    for isa in &isas {
        if !dir
            .join(format!("arch/wasm/configs/{isa}_defconfig"))
            .exists()
        {
            eprintln!(
                "linux: no instruction set {isa} (third_party/linux/arch/wasm/configs/{isa}_defconfig)"
            );
            return ExitCode::FAILURE;
        }
        let Some(base) = b.base.get(isa) else {
            eprintln!("linux: no base configuration for {isa} (third_party/linux/build.toml)");
            return ExitCode::FAILURE;
        };
        // (beside the kernels: Linux is GPL-2.0, and its source is this repository's third_party/linux)
        let notice = format!(
            "The Linux kernel {} for WebAssembly ({isa}), vmlinux.wasm and vmlinux-64.wasm: Linux at {} {} with \
             Tidemark's changes, as https://github.com/tidemarksh/tidemark builds it (third_party/linux: build.toml \
             names the commit, the patches and the configuration; arch/wasm and abi are the architecture). \
             GPL-2.0-only with the Linux-syscall-note: COPYING and LICENSES/.\n",
            b.source.about, b.source.url, b.source.commit
        );
        if !build(&root, &src, isa, &dir.join(base), &notice) {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn wasm_ld_reads_scripts() -> bool {
    Command::new("wasm-ld")
        .arg("--help")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("--script"))
}

/// `at` (in Linux's tree) a link to `ours`, unless it is one already.
fn link(at: &Path, ours: &Path) -> std::io::Result<()> {
    if std::fs::read_link(at).is_ok_and(|t| t == ours) {
        return Ok(());
    }
    if at.symlink_metadata().is_ok() {
        std::fs::remove_file(at)?;
    }
    std::os::unix::fs::symlink(ours, at)
}

/// Configure the kernel for `isa` from `base` (its modules built in) with the instruction set's defconfig over it, build
/// it out of the tree, and copy it out.
fn build(root: &Path, src: &Path, isa: &str, base: &Path, notice: &str) -> bool {
    let out = root.join(format!("target/third_party/linux-build/{isa}"));
    std::fs::create_dir_all(&out).expect("create the build directory");
    // the kernel is compiled for wasm64 by an unwrapped clang (Nix's wrapper adds options for the host): `nix
    // develop` names it for wasm32-wasip1, with its resource directory
    let cc = match std::env::var("CC_wasm32_wasip1") {
        Ok(cc) => format!(
            "{cc} {}",
            std::env::var("CFLAGS_wasm32_wasip1").unwrap_or_default()
        ),
        Err(_) => "clang".to_string(),
    };
    let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
    // the host tools that link OpenSSL (extract-cert) find it when they run: pkg-config's (Nix's, in `nix develop`)
    let host_ldflags = Command::new("pkg-config")
        .args(["--variable=libdir", "libcrypto"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            format!(
                "HOSTLDFLAGS=-Wl,-rpath,{}",
                String::from_utf8_lossy(&o.stdout).trim()
            )
        });
    let make = |args: &[&str]| {
        let mut c = Command::new("make");
        c.current_dir(src)
            .arg(format!("O={}", out.display()))
            .args(["ARCH=wasm", "LLVM=1", "LD=wasm-ld"])
            // (set, so that the tree's changes add no "+" to the release: arch/wasm/configs)
            .arg("LOCALVERSION=")
            .arg(format!("CC={cc}"))
            .args(host_ldflags.iter())
            // the same kernel from the same tree: who built it, where and when do not show in it
            .env("KBUILD_BUILD_USER", "tidemark")
            .env("KBUILD_BUILD_HOST", "tidemark")
            .env("KBUILD_BUILD_TIMESTAMP", commit_time(src))
            .env("KBUILD_BUILD_VERSION", "1")
            .args(args);
        if std::env::var_os("MAKEFLAGS").is_none() {
            c.arg(format!("-j{jobs}"));
        }
        c
    };
    let what = format!("Linux for {isa}");
    // the base's modules (=m) built in: with no modules, Linux would leave them out
    let base_text = match std::fs::read_to_string(base) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("linux: {}: {e}", base.display());
            return false;
        }
    };
    let ours = root.join(format!(
        "third_party/linux/arch/wasm/configs/{isa}_defconfig"
    ));
    let ours = std::fs::read_to_string(&ours).expect("read the instruction set's defconfig");
    let mut config: String = base_text
        .lines()
        .map(|l| {
            l.strip_suffix("=m")
                .map_or(l.to_string(), |k| format!("{k}=y"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    config.push('\n');
    config.push_str(&ours);
    std::fs::write(out.join(".config"), config).expect("write the kernel's .config");
    if !run(&format!("configuring {what}"), &mut make(&["olddefconfig"]))
        || !run(&format!("building {what}"), &mut make(&["vmlinux"]))
    {
        return false;
    }
    let dest: PathBuf = root.join(format!("target/third_party/linux/{isa}"));
    std::fs::create_dir_all(&dest).expect("create the kernel's directory");
    let k64 = dest.join("vmlinux-64.wasm");
    let k32 = dest.join("vmlinux.wasm");
    std::fs::copy(out.join("vmlinux"), &k64).expect("copy the kernel");
    // the same kernel on a 32-bit memory: its memory and its table become 32-bit, its addresses are wrapped to 32
    // bits where memory is read and written (the data keeps its layout: pointers stay 8 bytes)
    let lowered = run(
        &format!("{what} for a 32-bit memory"),
        Command::new("wasm-opt")
            .args(WASM_FEATURES)
            .arg("--memory64-lowering")
            // the functions' names: what the kernel's stack traces show (it has no symbol table of its own)
            .arg("--debuginfo")
            .arg(&k64)
            .arg("-o")
            .arg(&k32),
    );
    if !lowered {
        return false;
    }
    eprintln!("linux: {} and {}", k32.display(), k64.display());
    // (and with the other modules: target/modules/user/)
    let served = root.join(crate::MODULES).join("user").join(isa);
    std::fs::create_dir_all(&served).expect("create the modules' directory of the kernels");
    for k in [&k32, &k64] {
        std::fs::copy(k, served.join(k.file_name().unwrap()))
            .expect("copy the kernel for the page");
    }
    for license in [
        "COPYING",
        "LICENSES/preferred/GPL-2.0",
        "LICENSES/exceptions/Linux-syscall-note",
    ] {
        let to = served.join(license);
        std::fs::create_dir_all(to.parent().unwrap()).expect("create the licenses' directory");
        std::fs::copy(src.join(license), &to).expect("copy Linux's license");
    }
    std::fs::write(served.join("NOTICE.txt"), notice).expect("write the kernel's notice");
    // the machine kind these kernels make (a light one: `MachineKind` in packages/machine/src/machines.ts), and the
    // list of the light kinds served
    let names = [
        ("x86_64", "x86-64"),
        ("aarch64", "AArch64"),
        ("riscv64", "RISC-V"),
    ];
    let name = names
        .iter()
        .find(|(i, _)| *i == isa)
        .map_or(isa, |(_, n)| *n);
    let kind = serde_json::json!({
        "kind": format!("{isa}-light"),
        "formerly": [],
        "name": name,
        "description": format!("{name} Linux on Tidemark's own Linux kernel, without a PC emulated"),
        "firmware": [],
        "screens": ["virtio", "virgl"],
        "cpuModels": [],
        "cpuModel": "",
        "cpuFeatures": [],
        "kernelConsole": "console=hvc0",
        "smbios": false,
        "isa": isa,
        "light": true,
    });
    std::fs::write(served.join("machine.json"), format!("{kind:#}\n"))
        .expect("write the kind's description");
    let parent = served.parent().unwrap();
    let mut served_isas: Vec<String> = std::fs::read_dir(parent)
        .expect("read the page's directory of the kernels")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("machine.json").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    served_isas.sort();
    let list: Vec<String> = served_isas.iter().map(|i| format!("{i}-light")).collect();
    std::fs::write(
        parent.join("machines.json"),
        format!("{}\n", serde_json::json!(list)),
    )
    .expect("write the list of the light kinds");
    eprintln!("linux: {}", served.display());
    true
}

/// The wasm features the kernel is built with (arch/wasm/Makefile), and memory64, for Binaryen.
const WASM_FEATURES: &[&str] = &[
    "--enable-threads",
    "--enable-bulk-memory",
    "--enable-mutable-globals",
    "--enable-sign-ext",
    "--enable-nontrapping-float-to-int",
    "--enable-multivalue",
    "--enable-reference-types",
    "--enable-memory64",
];

/// The commit's date, as `date` prints it: the build's timestamp.
fn commit_time(src: &Path) -> String {
    let out = Command::new("git")
        .current_dir(src)
        .args([
            "log",
            "-1",
            "--format=%cd",
            "--date=format:%a %b %e %H:%M:%S UTC %Y",
        ])
        .env("TZ", "UTC")
        .output()
        .expect("run git");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}
