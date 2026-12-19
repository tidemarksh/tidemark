//! The one entry point for the project's tasks: `cargo xtask <command>`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod bindings;
mod code_oss;
mod dist;
mod gpu;
mod guest;
mod linux;
mod notices;
mod third_party;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("wasm") => wasm(std::env::args().nth(2).as_deref()),
        Some("firmware") => firmware(std::env::args().nth(2).as_deref()),
        Some("bindings") => bindings::bindings(),
        Some("third-party") => third_party::third_party(std::env::args().nth(2).as_deref()),
        Some("linux") => linux::linux(std::env::args().nth(2).as_deref()),
        Some("code-oss") => code_oss::code_oss(std::env::args().nth(2).as_deref()),
        Some("dist") => dist::dist(&std::env::args().skip(2).collect::<Vec<_>>()),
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
         wasm       build the machine's wasm module for each machine kind (each feature of crates/system/wasm)\n             \
         into target/modules/<kind>/tidemark.wasm, with what the kind offers (machine.json) and the\n             \
         list of kinds (machines.json); the engine's for each instruction set (each feature of\n             \
         crates/engine/wasm) into target/modules/engine/<isa>/engine.wasm (`wasm engine`: only these;\n             \
         `wasm user`: these and the light machine's devices, target/modules/user/devices.wasm);\n             \
         and the GPU renderers'\n             \
         modules (crates/io/gpu/*/module.toml, linking the third_party libraries)\n  \
         firmware   build the UEFI firmware of each machine kind (third_party/edk2/<kind>.toml) into\n             \
         target/modules/<kind>/firmware/; `firmware <kind>` builds one\n  \
         third-party  build the external projects the browser side uses (third_party/<project>/build.toml;\n             \
         the project and its toolchain fetched) into target/third_party/<project>/;\n             \
         `third-party <project>` builds one\n  \
         code-oss     build Code OSS's workbench and its server (third_party/code-oss/build.toml) into apps/play/public/,\n             \
         for the demo's editor (in `nix develop .#code-oss`)\n  \
         linux        build the Linux kernel for wasm of the light machine for each instruction set\n             \
         (third_party/linux/build.toml) into target/third_party/linux/<isa>/vmlinux.wasm; `linux <isa>` builds one\n  \
         bindings     make the Rust bindings of C headers (crates/io/gpu/*/bindings.toml) with bindgen; committed\n  \
         dist         build the public site and lay it out as it is served into target/dist: the VM app's and the\n             \
         demos' static sites, the large files for the file server, the portal (`dist --dl URL --relay URL`: other\n             \
         places than tidemark.sh's; docs/hosting/site.md)"
    );
}

/// Where the built modules, kernels, firmware and 3D renderers go, in the layout they are served in (the SDK's packages
/// are made from it, and development servers serve it).
pub(crate) const MODULES: &str = "target/modules";

pub(crate) fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The VM as one wasm module on a shared memory, for the web UI to serve. `only`: "engine", the engine's modules
/// alone (what the light machine needs of this task).
fn wasm(only: Option<&str>) -> ExitCode {
    let (engine_only, user) = match only {
        None => (false, false),
        Some("engine") => (true, false),
        Some("user") => (true, true),
        Some(other) => {
            eprintln!(
                "wasm: no part {other} (wasm engine builds the engine's modules alone; wasm user, them and the program \
                 product's devices)"
            );
            return ExitCode::FAILURE;
        }
    };
    let root = root();
    // shared memory needs the atomics target feature in every crate, the standard library included
    let hidden = Hidden::of(&root);
    let mut rustflags: Vec<String> = [
        "-Ctarget-feature=+atomics,+bulk-memory,+mutable-globals,+simd128",
        "-Clink-arg=--shared-memory",
        "-Clink-arg=--max-memory=4294967296",
        // every thread instantiates the module on the one memory, with its own stack and thread-local block
        "-Clink-arg=--import-memory",
        "-Clink-arg=--initial-memory=67108864",
        "-Clink-arg=--export=__stack_pointer",
        "-Clink-arg=--export=__wasm_init_tls",
        "-Clink-arg=--export=__tls_size",
        "-Clink-arg=--export=__tls_align",
        // where the allocator's first chunk ends: the page checks the guest OpenGL renderer's room is above it
        "-Clink-arg=--export=__heap_end",
        // translated code is put into the module's own function table
        "-Clink-arg=--export-table",
        "-Clink-arg=--growable-table",
    ]
    .iter()
    .map(|f| f.to_string())
    .collect();
    rustflags.extend(hidden.rustflags());
    let rustflags = rustflags.join("\x1f");
    let out = root.join(MODULES);
    std::fs::create_dir_all(&out).expect("create target/modules");
    // one module per machine kind: the same crate with that kind's feature
    let kinds = if engine_only {
        Vec::new()
    } else {
        machine_kinds(&root)
    };
    for kind in &kinds {
        if !build_module(
            &root,
            &rustflags,
            "tm-wasm",
            kind,
            &out.join(kind),
            "tidemark",
        ) {
            return ExitCode::FAILURE;
        }
        // what the kind offers, as its crate says (through the native tool, which has every kind built in)
        let info = Command::new("cargo")
            .current_dir(&root)
            .args([
                "run",
                "-q",
                "--release",
                "-p",
                "tm-run",
                "--",
                "--machine",
                kind,
                "--machine-info",
            ])
            .output()
            .expect("run tm-run");
        if !info.status.success() {
            eprintln!(
                "what the machine kind {kind} offers could not be had: {}",
                String::from_utf8_lossy(&info.stderr)
            );
            return ExitCode::FAILURE;
        }
        std::fs::write(out.join(kind).join("machine.json"), &info.stdout)
            .expect("write machine.json");
    }
    // the machine kinds, for the web UI to find them
    if !engine_only {
        let list = format!(
            "[{}]\n",
            kinds
                .iter()
                .map(|k| format!("\"{k}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        std::fs::write(out.join("machines.json"), list).expect("write machines.json");
        println!("target/modules/machines.json: {}", kinds.join(", "));
    }
    // one engine's module per instruction set: the same crate with that instruction set's feature
    for isa in features(&root, "crates/engine/wasm/Cargo.toml") {
        if !build_module(
            &root,
            &rustflags,
            "tm-engine-wasm",
            &isa,
            &out.join("engine").join(&isa),
            "engine",
        ) {
            return ExitCode::FAILURE;
        }
    }
    // the light machine's devices (one module: they do not depend on the instruction set)
    // (and the download module: the page fetches a machine's image through the relay with it; and the decoder of
    // prepared machines' saved memory)
    if user {
        return if build_module(
            &root,
            &rustflags,
            "tm-user-wasm",
            "devices",
            &out.join("user"),
            "devices",
        ) && build_download(&root, &hidden, &out)
            && build_unzstd(&root, &hidden, &out)
            && write_notices(&root, &out)
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if engine_only {
        return ExitCode::SUCCESS;
    }
    // the GPU renderers' modules
    if gpu::build(&root, &hidden) != ExitCode::SUCCESS {
        return ExitCode::FAILURE;
    }
    if !build_download(&root, &hidden, &out)
        || !build_unzstd(&root, &hidden, &out)
        || !write_notices(&root, &out)
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// The notices of the Rust the modules are built with, beside them (`notices::rust`).
fn write_notices(root: &Path, out: &Path) -> bool {
    match notices::rust(root) {
        Ok(text) => {
            let file = out.join("THIRD-PARTY-NOTICES.txt");
            std::fs::write(&file, text).expect("write the notices");
            println!("{}: the Rust crates' notices", file.display());
            true
        }
        Err(why) => {
            eprintln!("the notices: {why}");
            false
        }
    }
}

/// The paths of the machine a module is built on, which the module must not carry (they name the person who built it
/// and where): its source and target directories, cargo's home (the crates it fetched) and Rust's sysroot (the
/// standard library's sources), each replaced by a fixed name, so that the same sources make the same bytes anywhere.
pub(crate) struct Hidden(Vec<(PathBuf, &'static str)>);

impl Hidden {
    pub(crate) fn of(root: &Path) -> Hidden {
        let cargo_home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
        let sysroot = Command::new("rustc")
            .current_dir(root)
            .args(["--print", "sysroot"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
        let mut v = vec![(root.to_path_buf(), "/tidemark")];
        v.extend(cargo_home.map(|p| (p, "/cargo")));
        v.extend(sysroot.map(|p| (p, "/rustc")));
        Hidden(v)
    }
    pub(crate) fn rustflags(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(from, to)| format!("--remap-path-prefix={}={to}", from.display()))
            .collect()
    }
    pub(crate) fn cflags(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(from, to)| format!("-ffile-prefix-map={}={to}", from.display()))
            .collect()
    }
}

/// Where `cmd` is on PATH, if it is.
pub(crate) fn on_path(cmd: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}

/// The tools a task needs, all on PATH; if not, what is missing and where the tools come from.
pub(crate) fn need(task: &str, shell: &str, tools: &[String]) -> bool {
    let missing: Vec<&String> = tools.iter().filter(|t| on_path(t).is_none()).collect();
    if missing.is_empty() {
        return true;
    }
    eprintln!(
        "{task} needs {} on PATH: `nix develop{shell}` has every tool it needs (flake.nix), or install them (README)",
        missing
            .iter()
            .map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    false
}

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

/// Build `package` for the browser with `feature`, and write it into `dir` as `<stem>.wasm` and `<stem>-64.wasm`: with
/// the guest's memory and the functions on it, a 32-bit one (a machine of at most 4 GiB of guest memory) and a
/// 64-bit one. False: it failed (said why).
fn build_module(
    root: &Path,
    rustflags: &str,
    package: &str,
    feature: &str,
    dir: &Path,
    stem: &str,
) -> bool {
    let status = Command::new("cargo")
        .current_dir(root)
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags)
        .args([
            "build",
            "-Z",
            "build-std=std,panic_abort",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
            "-p",
            package,
            "--target-dir",
            "target/wasm",
            "--features",
            feature,
        ])
        .status()
        .expect("run cargo");
    if !status.success() {
        eprintln!("the wasm build of {package} ({feature}) failed");
        return false;
    }
    let built = root
        .join("target/wasm/wasm32-unknown-unknown/release")
        .join(format!("{}.wasm", package.replace('-', "_")));
    std::fs::create_dir_all(dir).expect("create the module's directory");
    let module = std::fs::read(&built).expect("read the module");
    for (file, guest64) in [
        (format!("{stem}.wasm"), false),
        (format!("{stem}-64.wasm"), true),
    ] {
        match guest::add_guest_memory(&module, guest64) {
            Ok(m) => std::fs::write(dir.join(&file), m).expect("write the module"),
            Err(e) => {
                eprintln!("the guest's memory in {}: {e}", dir.join(&file).display());
                return false;
            }
        }
    }
    println!(
        "{}: {} bytes",
        dir.join(format!("{stem}.wasm")).display(),
        module.len()
    );
    true
}

/// The features of a crate (each its own build of it).
fn features(root: &Path, manifest: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root.join(manifest)).expect("read the manifest");
    let m: toml::Table = toml::from_str(&text).expect("the manifest");
    m.get("features")
        .and_then(|f| f.as_table())
        .map(|t| t.keys().filter(|k| *k != "default").cloned().collect())
        .unwrap_or_default()
}

/// The machine kinds: the features of crates/system/wasm (each brings its machine crate).
fn machine_kinds(root: &Path) -> Vec<String> {
    // (in the order the file lists them: the first is the web UI's usual one)
    features(root, "crates/system/wasm/Cargo.toml")
}

/// How a machine kind's firmware is built (`third_party/edk2/<kind>.toml`).
#[derive(serde::Deserialize)]
struct FirmwareTarget {
    /// the machine kind (the file's name), not in the file
    #[serde(skip)]
    name: String,
    /// what it is, for its notice
    what: String,
    edk2: Edk2,
}

/// EDK2's part: the commit, its platform and architecture, the settings, the files built.
#[derive(serde::Deserialize)]
struct Edk2 {
    commit: String,
    about: String,
    arch: String,
    platform: String,
    build: String,
    code: String,
    vars: String,
    defines: Vec<String>,
    /// the commands the build runs, which must be on PATH (`${NAME}`: an environment variable's value)
    tools: Vec<String>,
    /// build options added to EDK2's tools_def (`NAME = flags`), as a platform's DSC would set them
    #[serde(default)]
    build_options: Vec<String>,
}

/// `${NAME}` in `s` replaced by that environment variable's value; the name of one that is not set.
fn expand_env(s: &str) -> Result<String, String> {
    let Some(at) = s.find("${") else {
        return Ok(s.to_string());
    };
    let rest = &s[at + 2..];
    let end = rest.find('}').ok_or_else(|| s.to_string())?;
    let name = &rest[..end];
    let value = std::env::var(name).map_err(|_| name.to_string())?;
    Ok(format!(
        "{}{value}{}",
        &s[..at],
        expand_env(&rest[end + 1..])?
    ))
}

/// The machine kinds whose firmware is built: the files `<kind>.toml` of third_party/edk2/.
fn firmware_targets(root: &Path) -> Vec<FirmwareTarget> {
    let mut targets = Vec::new();
    let dir = root.join("third_party/edk2");
    for entry in std::fs::read_dir(&dir).expect("read third_party/edk2/") {
        let file = entry.expect("read third_party/edk2/").path();
        if file.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        let text =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let mut t: FirmwareTarget =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        t.name = file.file_stem().unwrap().to_string_lossy().into_owned();
        targets.push(t);
    }
    targets.sort_by(|a, b| a.name.cmp(&b.name));
    targets
}

fn firmware(only: Option<&str>) -> ExitCode {
    let root = root();
    let all = firmware_targets(&root);
    let names: Vec<String> = all.iter().map(|t| t.name.clone()).collect();
    let targets: Vec<FirmwareTarget> = all
        .into_iter()
        .filter(|t| only.is_none_or(|o| o == t.name))
        .collect();
    if targets.is_empty() {
        eprintln!(
            "no firmware is called {}: {}",
            only.unwrap_or(""),
            names.join(" or ")
        );
        return ExitCode::FAILURE;
    }
    // (every firmware is built from one EDK2 checkout)
    let commit = targets[0].edk2.commit.clone();
    if let Some(t) = targets.iter().find(|t| t.edk2.commit != commit) {
        eprintln!(
            "the firmware of {} is built from another EDK2 commit: one at a time",
            t.name
        );
        return ExitCode::FAILURE;
    }
    let src = root
        .join("target/firmware")
        .join(format!("edk2-{}", &commit[..12]));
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
                    &commit,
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
    if head != commit {
        eprintln!("{} is at {head}, not {commit}", src.display());
        return ExitCode::FAILURE;
    }
    for t in &targets {
        let mut tools = Vec::new();
        for tool in &t.edk2.tools {
            match expand_env(tool) {
                Ok(tool) => tools.push(tool),
                Err(name) => {
                    eprintln!(
                        "the firmware of {} needs {name} set: `nix develop .#firmware` sets it (flake.nix)",
                        t.name
                    );
                    return ExitCode::FAILURE;
                }
            }
        }
        if !need(
            &format!("the firmware of {}", t.name),
            " .#firmware",
            &tools,
        ) {
            return ExitCode::FAILURE;
        }
    }
    for t in targets {
        let jobs = std::thread::available_parallelism().map_or(4, |n| n.get().min(4));
        let defines: String = t.edk2.defines.iter().map(|d| format!(" -D {d}")).collect();
        // (tools_def anew from EDK2's template each time, with this firmware's build options)
        let options: String = t
            .edk2
            .build_options
            .iter()
            .map(|o| format!("printf '%s\\n' '{o}' >> Conf/tools_def.txt\n"))
            .collect();
        let script = format!(
            "set -eo pipefail\n\
             export WORKSPACE=\"$PWD\"\n\
             make -C BaseTools -j{jobs} >/dev/null\n\
             rm -f Conf/tools_def.txt\n\
             . ./edksetup.sh BaseTools >/dev/null\n\
             {options}\
             build -q -a {} -t GCC -b RELEASE -p {} -n {jobs}{defines}\n",
            t.edk2.arch, t.edk2.platform
        );
        let built = run(
            &format!("building {}", t.edk2.platform),
            Command::new("bash").current_dir(&src).args(["-c", &script]),
        );
        if !built {
            return ExitCode::FAILURE;
        }
        let build = src.join("Build").join(&t.edk2.build).join("RELEASE_GCC");
        let out = root.join(MODULES).join(&t.name).join("firmware");
        // (the files are replaced in place, and only the stale ones removed: a development server that serves the
        // directory keeps seeing it)
        std::fs::create_dir_all(out.join("LICENSES")).expect("create the firmware's directory");
        // (under names every kind shares)
        for (built, to) in [(&t.edk2.code, "code.fd"), (&t.edk2.vars, "vars.fd")] {
            std::fs::copy(build.join("FV").join(built), out.join(to)).expect("copy the firmware");
        }
        if let Err(e) = notices(&t, &src, &build, &out) {
            eprintln!("the notices: {e}");
            return ExitCode::FAILURE;
        }
        eprintln!("{}: code.fd, vars.fd, NOTICE.txt, LICENSES/", out.display());
    }
    ExitCode::SUCCESS
}

/// NOTICE.txt and LICENSES/: EDK2's license, and those of the code from other projects (EDK2's submodules) that went
/// into the firmware: a submodule counts when the library around it was built for the machine.
fn notices(t: &FirmwareTarget, src: &Path, build: &Path, out: &Path) -> std::io::Result<()> {
    let mut notice = format!(
        "{}, built unmodified from {}\n\
         ({}), RELEASE, GCC, with{}{}.\n\nEDK2: BSD-2-Clause-Patent, LICENSES/edk2-License.txt\n",
        t.what,
        t.edk2.commit,
        t.edk2.about,
        t.edk2
            .defines
            .iter()
            .map(|d| format!(" {d}"))
            .collect::<String>(),
        t.edk2
            .build_options
            .iter()
            .map(|o| format!(", the build option {o}"))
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
        if !build.join(&t.edk2.arch).join(library).is_dir() {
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

/// The download module (TLS and the relay's protocol), into the page's directory `out`.
fn build_unzstd(root: &Path, hidden: &Hidden, out: &Path) -> bool {
    // the decoder of prepared machines' saved memory (zstd's C, through zstd-sys), with no imports
    let status = Command::new("cargo")
        .current_dir(root)
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", hidden.rustflags().join("\x1f"))
        .env(
            "CFLAGS_wasm32_unknown_unknown",
            format!(
                "{} {}",
                std::env::var("CFLAGS_wasm32_unknown_unknown").unwrap_or_default(),
                hidden.cflags().join(" ")
            ),
        )
        .args([
            "build",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
            "-p",
            "tm-unzstd-wasm",
            "--target-dir",
            "target/wasm",
        ])
        .status()
        .expect("run cargo");
    if !status.success() {
        eprintln!("the decoder module's build failed");
        return false;
    }
    let built = root.join("target/wasm/wasm32-unknown-unknown/release/tm_unzstd_wasm.wasm");
    std::fs::copy(&built, out.join("tidemark-unzstd.wasm")).expect("copy the decoder module");
    println!(
        "target/modules/tidemark-unzstd.wasm: {} bytes",
        std::fs::metadata(&built).unwrap().len()
    );
    true
}

fn build_download(root: &Path, hidden: &Hidden, out: &Path) -> bool {
    // the download module (TLS and the relay's protocol), for WASI: std's clock and randomness come from the page
    let status = Command::new("cargo")
        .current_dir(root)
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", hidden.rustflags().join("\x1f"))
        // (its C, ring's, too)
        .env(
            "CFLAGS_wasm32_wasip1",
            format!(
                "{} {}",
                std::env::var("CFLAGS_wasm32_wasip1").unwrap_or_default(),
                hidden.cflags().join(" ")
            ),
        )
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
        return false;
    }
    let built = root.join("target/wasm/wasm32-wasip1/release/tm_download_wasm.wasm");
    std::fs::copy(&built, out.join("tidemark-download.wasm")).expect("copy the download module");
    println!(
        "target/modules/tidemark-download.wasm: {} bytes",
        std::fs::metadata(&built).unwrap().len()
    );
    true
}
