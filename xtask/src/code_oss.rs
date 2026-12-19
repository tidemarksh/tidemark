//! `cargo xtask code-oss`: Code OSS (Visual Studio Code's open source, MIT), as `third_party/code-oss/build.toml`
//! says: fetched at a fixed commit into `target/third_party/code-oss/`, installed with the pnpm its release names
//! (through npx) and the Node.js on PATH (its major version checked). Its workbench (`vscode-web-min`) is copied to
//! `apps/play/public/code-oss/`, which the demo's editor serves; its server (`vscode-reh-linux-x64-min`), its native
//! modules built again in a container of the guest's distribution (`natives.sh`, with docker), is packed into
//! `apps/play/public/code-oss-server-linux-x64.tar.gz`, which the editor's image takes (`pnpm image`).

use std::path::Path;
use std::process::{Command, ExitCode};

use serde::Deserialize;

use crate::third_party::fetch;
use crate::{need, root, run};

#[derive(Deserialize)]
struct BuildFile {
    source: Source,
    node: String,
    pnpm: String,
    natives_on: String,
    leave_out: Vec<String>,
}

#[derive(Deserialize)]
struct Source {
    name: String,
    url: String,
    commit: String,
    about: String,
}

pub fn code_oss(only: Option<&str>) -> ExitCode {
    let arches: Vec<&str> = match only {
        None => vec!["x64", "arm64"],
        Some("x64" | "x86_64") => vec!["x64"],
        Some("arm64" | "aarch64") => vec!["arm64"],
        Some(other) => {
            eprintln!("code-oss: unknown arch {other:?} (expected x64 or arm64)");
            return ExitCode::FAILURE;
        }
    };
    let build_workbench = only.is_none();
    let root = root();
    let text = std::fs::read_to_string(root.join("third_party/code-oss/build.toml"))
        .expect("read third_party/code-oss/build.toml");
    let b: BuildFile = toml::from_str(&text).expect("third_party/code-oss/build.toml");
    if !need(
        "code-oss",
        " .#code-oss",
        &[
            "git",
            "node",
            "npx",
            "python3",
            "make",
            "pkg-config",
            "docker",
            "tar",
        ]
        .map(String::from),
    ) {
        return ExitCode::FAILURE;
    }
    let version = Command::new("node")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if !version
        .as_ref()
        .is_ok_and(|v| v.trim_start_matches('v').split('.').next() == Some(b.node.as_str()))
    {
        eprintln!(
            "code-oss: {} {} builds with Node.js {}, not {:?} (`nix develop .#code-oss` has it)",
            b.source.name, b.source.about, b.node, version
        );
        return ExitCode::FAILURE;
    }
    let build = root.join("target/third_party/code-oss");
    let src = build.join("source");
    if !fetch(&b.source.name, &b.source.url, &b.source.commit, &src) {
        return ExitCode::FAILURE;
    }
    let pnpm = format!("pnpm@{}", b.pnpm);
    let step = |what: &str, args: &[&str]| {
        let mut c = Command::new("npx");
        c.current_dir(&src).args(["-y", &pnpm]).args(args);
        run(&format!("code-oss: {what}"), &mut c)
    };
    // (the bundles are written beside the source: `../vscode-web`, `../vscode-reh-linux-<arch>`)
    if !step("install", &["install", "--frozen-lockfile"]) {
        return ExitCode::FAILURE;
    }
    if build_workbench {
        if !step("workbench", &["run", "gulp", "vscode-web-min"]) {
            return ExitCode::FAILURE;
        }
        let out = root.join("apps/play/public/code-oss");
        let _ = std::fs::remove_dir_all(&out);
        if let Err(e) = copy(&build.join("vscode-web"), &out) {
            eprintln!("code-oss: copy to {}: {e}", out.display());
            return ExitCode::FAILURE;
        }
        // (its license and third-party notices, served with it: the site's licenses.txt points at them)
        for notice in ["LICENSE.txt", "ThirdPartyNotices.txt"] {
            if let Err(e) = std::fs::copy(src.join(notice), out.join(notice)) {
                eprintln!("code-oss: copy {notice}: {e}");
                return ExitCode::FAILURE;
            }
        }
        println!(
            "code-oss: {} {} in {}",
            b.source.name,
            b.source.about,
            out.display()
        );
    }
    for arch in arches {
        let task = format!("vscode-reh-linux-{arch}-min");
        if !step(&format!("server ({arch})"), &["run", "gulp", &task]) {
            return ExitCode::FAILURE;
        }
        if let Err(e) = server(&root, &b, &build, &src, arch) {
            eprintln!("code-oss: the server ({arch}): {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// The server's tarball: its bundle, the native modules built in the guest's distribution, without what it leaves out.
fn server(root: &Path, b: &BuildFile, build: &Path, src: &Path, arch: &str) -> Result<(), String> {
    let docker_platform = match arch {
        "x64" => "linux/amd64",
        "arm64" => "linux/arm64",
        other => return Err(format!("unsupported arch {other}")),
    };
    let bundle = build.join(format!("vscode-reh-linux-{arch}"));
    let out = |c: &mut Command| -> Result<String, String> {
        let o = c.output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!(
                "command failed ({}): {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let mount = |from: &Path, to: &str, ro: bool| {
        format!("{}:{to}{}", from.display(), if ro { ":ro" } else { "" })
    };
    let version = out(Command::new("docker").args([
        "run",
        "--rm",
        "--platform",
        docker_platform,
        "-v",
        &mount(&bundle, "/bundle", true),
        &b.natives_on,
        "/bundle/node",
        "--version",
    ]))?;
    let owner = format!(
        "{}:{}",
        out(Command::new("id").arg("-u"))?,
        out(Command::new("id").arg("-g"))?
    );
    let natives = build.join(format!("natives-{arch}"));
    let _ = std::fs::remove_dir_all(&natives);
    std::fs::create_dir_all(&natives).map_err(|e| e.to_string())?;
    let script = root.join("third_party/code-oss/natives.sh");
    let mut docker = Command::new("docker");
    docker.args([
        "run",
        "--rm",
        "--platform",
        docker_platform,
        "-e",
        &format!("NODE_VERSION={}", version.trim_start_matches('v')),
        "-e",
        &format!("NODE_ARCH={arch}"),
        "-e",
        &format!("PNPM_VERSION={}", b.pnpm),
        "-e",
        &format!("OWNER={owner}"),
        "-v",
        &mount(src, "/src", true),
        "-v",
        &mount(&natives, "/out", false),
        "-v",
        &mount(&script, "/natives.sh", true),
        &b.natives_on,
        "bash",
        "/natives.sh",
    ]);
    if !run(
        &format!("code-oss: the server's native modules ({arch})"),
        &mut docker,
    ) {
        return Err(format!(
            "its native modules did not build in {} ({docker_platform})",
            b.natives_on
        ));
    }
    // the bundle again, its native modules replaced, without what it leaves out
    let packed = build.join(format!("server-{arch}"));
    let _ = std::fs::remove_dir_all(&packed);
    copy(&bundle, &packed).map_err(|e| e.to_string())?;
    replace_natives(&natives, &natives, &packed.join("node_modules"))?;
    for gone in &b.leave_out {
        let _ = std::fs::remove_dir_all(packed.join(gone));
    }
    let tarball = root.join(format!("apps/play/public/code-oss-server-linux-{arch}.tar.gz"));
    let mut tar = Command::new("tar");
    tar.arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(&packed)
        .arg(".");
    if !run(&format!("code-oss: the server's tarball ({arch})"), &mut tar) {
        return Err("tar failed".into());
    }
    println!("code-oss: the server in {}", tarball.display());
    Ok(())
}

/// Each `.node` file under `dir` (below `top`) put over the same place under `modules`, where one is there.
fn replace_natives(top: &Path, dir: &Path, modules: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            replace_natives(top, &path, modules)?;
        } else if path.extension().is_some_and(|e| e == "node") {
            let place = modules.join(path.strip_prefix(top).unwrap());
            if place.exists() {
                std::fs::copy(&path, &place).map_err(|e| format!("{}: {e}", place.display()))?;
            }
        }
    }
    Ok(())
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
