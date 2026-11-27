//! The renderers' modules for the machine tab's GPU worker: each `crates/io/gpu/<crate>/module.toml` is that crate built
//! for wasm (a static library, without std: its allocator is the module's malloc) and linked by Emscripten with the
//! third_party libraries it names (`cargo xtask third-party` builds them), into `packages/webui/public/<out>`, with
//! their notices beside it. This file knows how to build and link, not any renderer.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::Deserialize;

use crate::{Hidden, need, run};

#[derive(Deserialize)]
struct Module {
    /// where it goes under packages/webui/public (its wasm beside it)
    out: String,
    /// the third_party static libraries it links: `<project>/<library>` (or `<project>`: its library of its name)
    libraries: Vec<String>,
    /// those of them linked whole (every object, as their project's own build links them: what only weak symbols
    /// name would be left out otherwise)
    #[serde(default)]
    whole: Vec<String>,
    /// more notices for NOTICE.txt (what Emscripten links in by a flag, as a port): a title and a file
    /// (`{port:<name>}`: the port's directory in Emscripten's cache)
    #[serde(default)]
    notices: Vec<ExtraNotice>,
    /// Emscripten's --pre-js, beside module.toml
    pre_js: Option<String>,
    /// Emscripten's --js-library (functions the module calls in JS), beside module.toml
    js_library: Option<String>,
    flags: Vec<String>,
    /// the functions the worker calls
    exports: Vec<String>,
}

#[derive(Deserialize)]
struct ExtraNotice {
    title: String,
    file: String,
}

/// The crates with a module.toml.
fn modules(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root.join("crates/io/gpu"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.join("module.toml").exists())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

pub fn build(root: &Path, hidden: &Hidden) -> ExitCode {
    let dirs = modules(root);
    if dirs.is_empty() {
        return ExitCode::SUCCESS;
    }
    if !need("the GPU renderers' modules", "", &["emcc".to_string()]) {
        return ExitCode::FAILURE;
    }
    let Some(version) = crate::third_party::emscripten_version() else {
        eprintln!("emcc --version did not say its version");
        return ExitCode::FAILURE;
    };
    for dir in dirs {
        let read = |f: &str| {
            std::fs::read_to_string(dir.join(f))
                .map_err(|e| format!("{}: {e}", dir.join(f).display()))
        };
        let (m, package) = match read("module.toml")
            .and_then(|t| toml::from_str::<Module>(&t).map_err(|e| e.to_string()))
            .and_then(|m| {
                let manifest: toml::Table =
                    toml::from_str(&read("Cargo.toml")?).map_err(|e| e.to_string())?;
                let name = manifest
                    .get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    .ok_or("no package name")?
                    .to_string();
                Ok((m, name))
            }) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        };
        // the crate, for wasm without std (atomics: the module's memory is the VM's shared one)
        let mut flags = vec![
            "-Ctarget-feature=+atomics,+bulk-memory,+mutable-globals".to_string(),
            "-Cpanic=abort".to_string(),
        ];
        flags.extend(hidden.rustflags());
        let built = run(
            &format!("building {package}"),
            Command::new("cargo")
                .current_dir(root)
                .env_remove("RUSTFLAGS")
                .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
                .args([
                    "build",
                    "-p",
                    &package,
                    "--release",
                    "--target",
                    "wasm32-unknown-unknown",
                ])
                .args(["-Z", "build-std=core,alloc", "--target-dir", "target/gpu"]),
        );
        if !built {
            return ExitCode::FAILURE;
        }
        let staticlib = root.join(format!(
            "target/gpu/wasm32-unknown-unknown/release/lib{}.a",
            package.replace('-', "_")
        ));
        // the libraries it links, and their projects' notices (each once)
        let mut libs = Vec::new();
        let mut notice = format!(
            "{} (its module and wasm): Tidemark's {package} (Apache-2.0), linked with:\n",
            m.out
        );
        let mut projects: Vec<&str> = Vec::new();
        for lib in &m.libraries {
            let (project, name) = lib.split_once('/').unwrap_or((lib, lib));
            let at = root.join("target/third_party").join(project);
            let a = at.join(format!("lib{name}.a"));
            if !a.exists() {
                eprintln!(
                    "{} is not there: run cargo xtask third-party first",
                    a.display()
                );
                return ExitCode::FAILURE;
            }
            if m.whole.contains(lib) {
                libs.push(PathBuf::from("-Wl,--whole-archive"));
                libs.push(a);
                libs.push(PathBuf::from("-Wl,--no-whole-archive"));
            } else {
                libs.push(a);
            }
            if projects.contains(&project) {
                continue;
            }
            projects.push(project);
            match std::fs::read_to_string(at.join("NOTICE.txt")) {
                Ok(t) => notice.push_str(&format!("\n{t}")),
                Err(e) => {
                    eprintln!("{}: {e}", at.join("NOTICE.txt").display());
                    return ExitCode::FAILURE;
                }
            }
        }
        let out = root.join("packages/webui/public").join(&m.out);
        let out_dir = out.parent().unwrap();
        std::fs::create_dir_all(out_dir).expect("create the module's directory");
        let exports = format!(
            "-sEXPORTED_FUNCTIONS={}",
            m.exports
                .iter()
                .map(|e| format!("_{e}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut link = Command::new("emcc");
        link.env(
            "EM_CACHE",
            crate::third_party::emscripten_cache(root, &version),
        )
        .arg(&staticlib)
        .args(&libs)
        .arg("-o")
        .arg(&out)
        // (a flag `@file` names a file beside module.toml)
        .args(m.flags.iter().map(|f| match f.split_once("=@") {
            Some((flag, file)) => format!("{flag}=@{}", dir.join(file).display()),
            None => f.clone(),
        }))
        .arg(exports);
        if let Some(pre) = &m.pre_js {
            link.arg("--pre-js").arg(dir.join(pre));
        }
        if let Some(lib) = &m.js_library {
            link.arg("--js-library").arg(dir.join(lib));
        }
        // the renderers' runtime's reach into the guest's memory (tm_gpu_rt::guest): every renderer links it
        link.arg("--js-library")
            .arg(root.join("crates/io/gpu/rt/guest.js"));
        if !run(&format!("linking {}", m.out), &mut link) {
            return ExitCode::FAILURE;
        }
        // an explicit Asyncify list must hold every function Asyncify finds reaching a switch by direct calls
        if let Some(list) = m
            .flags
            .iter()
            .find_map(|f| f.strip_prefix("-sASYNCIFY_ONLY=@"))
            && let Err(missing) = asyncify_check(&dir.join(list), &link, &out)
        {
            eprintln!(
                "{}: these functions reach a fiber's switch but are not in {list}:\n  {}",
                m.out,
                missing.join("\n  ")
            );
            return ExitCode::FAILURE;
        }
        // (a port's notice: it is fetched by the link)
        let cache = crate::third_party::emscripten_cache(root, &version);
        for n in &m.notices {
            let file = n
                .file
                .replace("{port:", &format!("{}/ports/", cache.display()))
                .replacen('}', "", 1);
            match std::fs::read_to_string(&file) {
                Ok(t) => notice.push_str(&format!("\n{}\n\n{t}", n.title)),
                Err(e) => {
                    eprintln!(
                        "{file}: {e} (the port is fetched when the module is linked: link it once)"
                    );
                    return ExitCode::FAILURE;
                }
            }
        }
        std::fs::write(out_dir.join("NOTICE.txt"), notice).expect("write the notice");
        let wasm = out.with_extension("wasm");
        println!(
            "packages/webui/public/{}: {} bytes, its wasm {} bytes",
            m.out,
            std::fs::metadata(&out).map_or(0, |m| m.len()),
            std::fs::metadata(&wasm).map_or(0, |m| m.len())
        );
    }
    ExitCode::SUCCESS
}

/// Link once more in Asyncify's advise mode (its own analysis, indirect calls left out), and find the functions it
/// says can change the state that the explicit list (JSON strings; `*` matches anything) does not name.
fn asyncify_check(list: &Path, link: &Command, out: &Path) -> Result<(), Vec<String>> {
    let args: Vec<String> = link
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let text =
        std::fs::read_to_string(list).map_err(|e| vec![format!("{}: {e}", list.display())])?;
    let patterns: Vec<String> = text
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect();
    let probe = out.with_file_name("asyncify-check.mjs");
    let mut c = Command::new("emcc");
    let mut skip = false;
    for a in &args {
        if skip {
            skip = false;
            continue;
        }
        if a == "-o" {
            c.arg("-o").arg(&probe);
            skip = true;
        } else if a.starts_with("-sASYNCIFY_ONLY=") {
            c.args(["-sASYNCIFY_IGNORE_INDIRECT=1", "-sASYNCIFY_ADVISE"]);
        } else {
            c.arg(a);
        }
    }
    for (k, v) in link.get_envs() {
        if let Some(v) = v {
            c.env(k, v);
        }
    }
    let output = c.output().map_err(|e| vec![format!("emcc: {e}")])?;
    let _ = std::fs::remove_file(&probe);
    let _ = std::fs::remove_file(probe.with_extension("wasm"));
    let said = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    let matches = |name: &str| {
        patterns.iter().any(|p| {
            let parts: Vec<&str> = p.split('*').collect();
            let mut at = 0;
            for (k, part) in parts.iter().enumerate() {
                if k == 0 && !p.starts_with('*') {
                    if !name.starts_with(part) {
                        return false;
                    }
                    at = part.len();
                    continue;
                }
                match name[at..].find(part) {
                    Some(i) => at += i + part.len(),
                    None => return false,
                }
            }
            p.ends_with('*') || at == name.len()
        })
    };
    let mut missing: Vec<String> = said
        .lines()
        .filter_map(|l| l.strip_prefix("[asyncify] "))
        // (the import that switches is not a function of the module)
        .filter(|l| !l.contains(" is an import "))
        .filter_map(|l| {
            l.split(" can change the state")
                .next()
                .filter(|_| l.contains(" can change the state"))
        })
        .filter(|name| !matches(name))
        .map(str::to_string)
        .collect();
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}
