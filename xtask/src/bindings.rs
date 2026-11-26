//! `cargo xtask bindings`: the Rust bindings of C headers our wasm code calls, each crate's `bindings.toml` turned
//! into its `src/bindings.rs` by bindgen, as Emscripten's clang sees the headers for wasm64 (its flags from
//! `emcc -m64 --cflags`: the renderers are 64-bit, design/memory-ja.md). The result is committed: building and testing need neither bindgen nor the headers; run this when
//! a header's version changes. This file knows bindgen, not any library.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::Deserialize;

use crate::{need, root, run};

#[derive(Deserialize)]
struct Bindings {
    headers: Vec<String>,
    includes: Vec<String>,
    /// clang's own (definitions the headers expect)
    #[serde(default)]
    flags: Vec<String>,
    functions: Vec<String>,
    types: Vec<String>,
    vars: Vec<String>,
}

/// The places in `s`: `{source:<project>}` and `{generated:<project>}` (a third_party project's checkout and generated
/// files, as `cargo xtask third-party` left them), `{port:<name>}` (an Emscripten port's directory in the cache:
/// fetched first).
fn expand(root: &Path, cache: &Path, s: &str) -> Result<String, String> {
    let mut s = s.to_string();
    for kind in ["{source:", "{generated:", "{port:"] {
        while let Some(at) = s.find(kind) {
            let end = s[at..].find('}').ok_or_else(|| s.clone())? + at;
            let name = s[at + kind.len()..end].to_string();
            let place = if kind == "{port:" {
                let ok = Command::new("embuilder")
                    .env("EM_CACHE", cache)
                    .args(["build", &name])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if !ok {
                    return Err(format!("embuilder build {name} failed"));
                }
                cache.join("ports").join(&name)
            } else {
                let (src, made) = crate::third_party::other(root, &name)?;
                if kind == "{source:" { src } else { made }
            };
            if !place.exists() {
                return Err(format!(
                    "{} is not there: run cargo xtask third-party first",
                    place.display()
                ));
            }
            s.replace_range(at..=end, &place.display().to_string());
        }
    }
    Ok(s)
}

pub fn bindings() -> ExitCode {
    let root = root();
    if !need(
        "the bindings",
        "",
        &["bindgen".to_string(), "emcc".to_string()],
    ) {
        return ExitCode::FAILURE;
    }
    // Emscripten's clang flags (its sysroot), as it would compile for wasm64
    let Some(version) = crate::third_party::emscripten_version() else {
        eprintln!("emcc --version did not say its version");
        return ExitCode::FAILURE;
    };
    let cache = crate::third_party::emscripten_cache(&root, &version);
    if !cache.join("sysroot/include/emscripten").exists() {
        eprintln!(
            "{} has no sysroot yet: run cargo xtask third-party first",
            cache.display()
        );
        return ExitCode::FAILURE;
    }
    // (its clang's own headers, as emcc compiles with them)
    let resource = match Command::new("emcc").arg("-print-resource-dir").output() {
        Ok(o) if o.status.success() => PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()),
        _ => {
            eprintln!("emcc -print-resource-dir failed");
            return ExitCode::FAILURE;
        }
    };
    let cflags = match Command::new("emcc")
        .env("EM_CACHE", &cache)
        .args(["-m64", "--cflags"])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => {
            eprintln!("emcc --cflags failed");
            return ExitCode::FAILURE;
        }
    };
    let mut crates: Vec<PathBuf> = std::fs::read_dir(root.join("crates/gpu"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.join("bindings.toml").exists())
                .collect()
        })
        .unwrap_or_default();
    crates.sort();
    for dir in crates {
        let file = dir.join("bindings.toml");
        let b: Bindings = match std::fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|t| toml::from_str(&t).map_err(|e| e.to_string()))
        {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{}: {e}", file.display());
                return ExitCode::FAILURE;
            }
        };
        let expanded = |list: &[String]| -> Result<Vec<String>, String> {
            list.iter().map(|s| expand(&root, &cache, s)).collect()
        };
        let (headers, includes) = match (expanded(&b.headers), expanded(&b.includes)) {
            (Ok(h), Ok(i)) => (h, i),
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("{}: {e}", file.display());
                return ExitCode::FAILURE;
            }
        };
        // one header that includes them all
        let wrapper = root
            .join("target/bindings")
            .join(format!("{}.h", dir.file_name().unwrap().to_string_lossy()));
        std::fs::create_dir_all(wrapper.parent().unwrap()).expect("create target/bindings");
        let text: String = headers
            .iter()
            .map(|h| format!("#include \"{h}\"\n"))
            .collect();
        std::fs::write(&wrapper, text).expect("write the wrapper header");
        let out = dir.join("src/bindings.rs");
        let mut c = Command::new("bindgen");
        c.arg(&wrapper)
            .args([
                "--use-core",
                "--no-layout-tests",
                "--no-doc-comments",
                "--ctypes-prefix",
                "core::ffi",
            ])
            .args([
                "--default-enum-style",
                "consts",
                "--merge-extern-blocks",
                "--sort-semantically",
            ])
            // (constants that are macros of macros, as the libc's errno values, evaluated by clang)
            .arg("--clang-macro-fallback")
            .arg("-o")
            .arg(&out);
        for f in &b.functions {
            c.args(["--allowlist-function", f]);
        }
        for t in &b.types {
            c.args(["--allowlist-type", t]);
        }
        for v in &b.vars {
            c.args(["--allowlist-var", v]);
        }
        // (wasm32's symbols are hidden by default, and bindgen leaves hidden functions out)
        c.arg("--")
            .args(cflags.split_whitespace())
            .arg("-fvisibility=default");
        c.arg(format!("-resource-dir={}", resource.display()));
        c.args(&b.flags);
        for i in &includes {
            let i = if Path::new(i).is_absolute() {
                PathBuf::from(i)
            } else {
                root.join(i)
            };
            c.arg(format!("-I{}", i.display()));
        }
        if !run(&format!("bindgen for {}", dir.display()), &mut c) {
            return ExitCode::FAILURE;
        }
        // (the machine's paths do not go into the repository)
        let generated = std::fs::read_to_string(&out).expect("read the bindings");
        let cleaned = generated.replace(&format!("{}/", root.display()), "");
        std::fs::write(&out, cleaned).expect("write the bindings");
        println!(
            "{}: {} lines",
            out.strip_prefix(&root).unwrap_or(&out).display(),
            std::fs::read_to_string(&out).unwrap().lines().count()
        );
    }
    ExitCode::SUCCESS
}
