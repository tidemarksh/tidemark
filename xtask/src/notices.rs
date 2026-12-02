//! The notices of what is built into what is served: the Rust crates and the standard library linked into the wasm
//! modules (`target/modules/THIRD-PARTY-NOTICES.txt`, made by `cargo xtask wasm`, served and packed with the
//! modules), and the npm packages bundled into a site's pages (its `licenses.txt`, made by `cargo xtask dist`). Each
//! package is named with its version and license, followed by the license files it ships, each distinct text once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The crates built for wasm: the machines', the engine's, the light machine's devices', the downloads', the saved
/// memory's decoder, and the GPU renderers' (with the C libraries they link, whose notices are beside them).
const WASM_CRATES: [&str; 7] = [
    "tm-wasm",
    "tm-engine-wasm",
    "tm-user-wasm",
    "tm-download-wasm",
    "tm-unzstd-wasm",
    "tm-gpu-virgl",
    "tm-gpu-venus",
];

/// A package's license files: those at its top whose names say so.
fn license_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let n = p
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_ascii_uppercase();
            [
                "LICENSE",
                "LICENCE",
                "COPYING",
                "NOTICE",
                "COPYRIGHT",
                "UNLICENSE",
            ]
            .iter()
            .any(|k| n.starts_with(k))
        })
        .collect();
    files.sort();
    files
}

/// The notices of `packages` (name, version, license, directory), each license text once (a later package whose
/// file has the same text names the earlier one).
fn notices(packages: &[(String, String, String, PathBuf)]) -> String {
    let mut out = String::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for (name, version, license, dir) in packages {
        out.push_str(&format!("== {name} {version} ({license})\n\n"));
        let files = license_files(dir);
        if files.is_empty() {
            out.push_str(
                "(the package ships no license file: its license is the one named above)\n\n",
            );
        }
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            let file = f.file_name().unwrap().to_string_lossy().into_owned();
            match seen.get(text.trim()) {
                Some(first) => out.push_str(&format!("{file}: the same text as {first}'s\n\n")),
                None => {
                    out.push_str(&format!("-- {file}\n\n{}\n\n", text.trim_end()));
                    seen.insert(
                        text.trim().to_string(),
                        format!("{name} {version} ({file})"),
                    );
                }
            }
        }
    }
    out
}

/// The Rust notices of the wasm modules: the standard library's (from the toolchain's own notice) and those of
/// every crate from crates.io the modules link (their normal dependencies, for wasm).
pub(crate) fn rust(root: &Path) -> Result<String, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(&cargo)
        .current_dir(root)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            "wasm32-unknown-unknown",
        ])
        .output()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let packages: HashMap<&str, &serde_json::Value> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p))
        .collect();
    let nodes: HashMap<&str, &serde_json::Value> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let mut stack: Vec<&str> = packages
        .values()
        .filter(|p| WASM_CRATES.contains(&p["name"].as_str().unwrap()))
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for d in nodes[id]["deps"].as_array().unwrap() {
            let normal = d["dep_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["kind"].is_null());
            if normal {
                stack.push(d["pkg"].as_str().unwrap());
            }
        }
    }
    let mut external: BTreeMap<(String, String), (String, PathBuf)> = BTreeMap::new();
    for id in seen {
        let p = packages[id];
        if p["source"].is_null() {
            continue;
        }
        let dir = Path::new(p["manifest_path"].as_str().unwrap())
            .parent()
            .unwrap()
            .to_path_buf();
        external.insert(
            (
                p["name"].as_str().unwrap().to_string(),
                p["version"].as_str().unwrap().to_string(),
            ),
            (p["license"].as_str().unwrap_or("?").to_string(), dir),
        );
    }
    let list: Vec<_> = external
        .into_iter()
        .map(|((n, v), (l, d))| (n, v, l, d))
        .collect();

    let mut text = String::from(
        "Third-party notices of Tidemark's wasm modules (the machines', the engine's, the light machine's devices', the \
         downloads', the saved memory's decoder and the GPU renderers'): the Rust standard library and the crates they \
         are built with (zstd's C, in zstd-sys, among them). The UEFI \
         firmware, the light machines' Linux kernels and the C libraries of the GPU renderers have their own notices \
         beside them (NOTICE.txt, LICENSES/, COPYING).\n\n",
    );
    text.push_str(&std_notice());
    text.push_str(&format!(
        "\n\n== Crates ({} from crates.io)\n\n",
        list.len()
    ));
    text.push_str(&notices(&list));
    Ok(text)
}

/// The Rust standard library's notice, as the toolchain ships it (its COPYRIGHT-library.html, as text).
fn std_notice() -> String {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let html =
        std::fs::read_to_string(Path::new(&sysroot).join("share/doc/rust/COPYRIGHT-library.html"))
            .unwrap_or_default();
    let mut text = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let mut lines: Vec<&str> = Vec::new();
    for l in text.lines().map(str::trim_end) {
        if !(l.trim().is_empty() && lines.last().is_some_and(|p| p.trim().is_empty())) {
            lines.push(l);
        }
    }
    format!(
        "== The Rust standard library (MIT OR Apache-2.0, with its own dependencies)\n\n{}",
        lines.join("\n").trim()
    )
}

/// The npm packages bundled into the pages of the app in `dir` (its production dependencies and theirs, but the
/// workspace's own), with their notices.
pub(crate) fn npm(root: &Path, dir: &str) -> Result<String, String> {
    let out = Command::new("pnpm")
        .current_dir(root.join(dir))
        .args(["list", "--prod", "--depth", "Infinity", "--json"])
        .output()
        .map_err(|e| format!("pnpm list: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "pnpm list in {dir}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let tree: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    // (pnpm lists every project of the workspace, and a package it listed before only as "deduped", without its
    // dependencies: those are taken from where it is listed in full)
    let mut full: HashMap<String, serde_json::Value> = HashMap::new();
    fn gather(deps: &serde_json::Value, full: &mut HashMap<String, serde_json::Value>) {
        let Some(deps) = deps.as_object() else { return };
        for d in deps.values() {
            if d["deduped"].as_bool() != Some(true) && d["dependencies"].is_object() {
                full.entry(d["path"].as_str().unwrap_or("").to_string())
                    .or_insert_with(|| d["dependencies"].clone());
            }
            gather(&d["dependencies"], full);
        }
    }
    for project in tree.as_array().into_iter().flatten() {
        gather(&project["dependencies"], &mut full);
    }
    let mut found: BTreeMap<(String, String), PathBuf> = BTreeMap::new();
    fn walk(
        deps: &serde_json::Value,
        full: &HashMap<String, serde_json::Value>,
        found: &mut BTreeMap<(String, String), PathBuf>,
        seen: &mut HashSet<String>,
    ) {
        let Some(deps) = deps.as_object() else { return };
        for (name, d) in deps {
            let version = d["version"].as_str().unwrap_or("");
            let path = d["path"].as_str().unwrap_or("").to_string();
            if !seen.insert(path.clone()) {
                continue;
            }
            // (the workspace's own packages: ours, under the project's license; their dependencies are walked)
            let ours = version.starts_with("link:") || !path.contains("node_modules");
            if !ours {
                found.insert((name.clone(), version.to_string()), PathBuf::from(&path));
            }
            let children = if d["dependencies"].is_object() {
                &d["dependencies"]
            } else {
                full.get(&path).unwrap_or(&serde_json::Value::Null)
            };
            walk(children, full, found, seen);
        }
    }
    let name = std::fs::read_to_string(root.join(dir).join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|j| j["name"].as_str().map(str::to_string))
        .ok_or_else(|| format!("{dir}/package.json has no name"))?;
    for project in tree.as_array().into_iter().flatten() {
        if project["name"].as_str() == Some(name.as_str()) {
            walk(
                &project["dependencies"],
                &full,
                &mut found,
                &mut HashSet::new(),
            );
        }
    }
    let list: Vec<_> = found
        .into_iter()
        .map(|((name, version), path)| {
            let license = std::fs::read_to_string(path.join("package.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|j| j["license"].as_str().map(str::to_string))
                .unwrap_or_else(|| "?".into());
            (name, version, license, path)
        })
        .collect();
    Ok(notices(&list))
}
