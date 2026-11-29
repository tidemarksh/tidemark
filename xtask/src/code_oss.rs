//! `cargo xtask code-oss`: Code OSS's web workbench (Visual Studio Code's open source, MIT), as
//! `third_party/code-oss/build.toml` says: fetched at a fixed commit into `target/third_party/code-oss/`, installed
//! with the pnpm its release names (through npx) and the Node.js on PATH (its major version checked), bundled
//! (`vscode-web-min`), and copied to `apps/play/public/code-oss/`, which the demo's editor serves.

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
}

#[derive(Deserialize)]
struct Source {
    name: String,
    url: String,
    commit: String,
    about: String,
}

pub fn code_oss() -> ExitCode {
    let root = root();
    let text = std::fs::read_to_string(root.join("third_party/code-oss/build.toml"))
        .expect("read third_party/code-oss/build.toml");
    let b: BuildFile = toml::from_str(&text).expect("third_party/code-oss/build.toml");
    if !need(
        "code-oss",
        " .#code-oss",
        &["git", "node", "npx", "python3", "make", "pkg-config"].map(String::from),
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
    // (the bundle is written beside the source: `../vscode-web`)
    if !step("install", &["install", "--frozen-lockfile"])
        || !step("bundle", &["run", "gulp", "vscode-web-min"])
    {
        return ExitCode::FAILURE;
    }
    let out = root.join("apps/play/public/code-oss");
    let _ = std::fs::remove_dir_all(&out);
    if let Err(e) = copy(&build.join("vscode-web"), &out) {
        eprintln!("code-oss: copy to {}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    println!(
        "code-oss: {} {} in {}",
        b.source.name,
        b.source.about,
        out.display()
    );
    ExitCode::SUCCESS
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
