//! The public site, built and laid out as it is served (`cargo xtask dist [--dl URL] [--relay URL] [--portal URL]
//! [--pages ORIGINS]`), into
//! target/dist (docs/hosting/site.md says where each part goes):
//!
//! - `pages/vm`, `pages/play`: the VM app and the demos' site (static, each with its `_headers`: the cross-origin
//!   isolation the machines' shared memory needs), built to take the machines' modules, the prepared machines and the
//!   relay from where the public site has them;
//! - `dl/<version>/`: the large files, on the file server: the machines' modules, firmware and kernels (`modules/`),
//!   and the demos' prepared machines (`prepared/`), under the SDK's version (a prepared machine belongs to the
//!   modules it was made with);
//! - `portal`: the portal's site, served for every `<name>.portal.<domain>` (its server answers every path that is not
//!   under `/__tidemark/` with its page), with the editor's webviews (Code OSS's `pre/`) under `/__tidemark/webview/`.
//!
//! It needs what the site is made of built first: the modules, firmware and kernels (`cargo xtask wasm`, `wasm user`,
//! `linux <isa>`, `firmware`), the editor (`cargo xtask code-oss`) and the demos' prepared machine (`pnpm image` and
//! `pnpm prepare-demo` in apps/play); and pnpm (in `nix develop .#web`). It checks what the static host takes: no
//! file over 25 MiB, no more than 20,000 files a site.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::{MODULES, root};

/// The file server of the public site, and its relay, unless named.
const DL: &str = "https://dl.tidemark.sh/";
const RELAY: &str = "wss://relay.tidemark.sh/";
/// The portal's site, whose name portals open under (`<name>.portal.tidemark.sh`); the editor's webviews are there
/// too. The pages that may open portals, unless named: Tidemark's sites.
const PORTAL: &str = "https://portal.tidemark.sh/";
const PAGES: &str = "https://play.tidemark.sh,https://vm.tidemark.sh";

/// The static host's limits: a file's size, a site's files.
const MAX_FILE: u64 = 25 << 20;
const MAX_FILES: usize = 20_000;

/// The cross-origin isolation of every page of a site (Cloudflare Pages' `_headers`).
const HEADERS: &str =
    "/*\n  Cross-Origin-Opener-Policy: same-origin\n  Cross-Origin-Embedder-Policy: require-corp\n";
/// The demos' site's too: the editor's files may be read from another origin (its webviews are on the portal's).
const EDITOR_HEADERS: &str =
    "/code-oss/*\n  Access-Control-Allow-Origin: *\n  Cross-Origin-Resource-Policy: cross-origin\n";

/// The demos' prepared machines (apps/play/public/prepared/<name>).
const PREPARED: [&str; 1] = ["demo"];

pub(crate) fn dist(args: &[String]) -> ExitCode {
    let mut dl = DL.to_string();
    let mut relay = RELAY.to_string();
    let mut portal = PORTAL.to_string();
    let mut pages = PAGES.to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--dl", Some(v)) => dl = with_slash(v),
            ("--relay", Some(v)) => relay = with_slash(v),
            ("--portal", Some(v)) => portal = with_slash(v),
            ("--pages", Some(v)) => pages = v.clone(),
            _ => {
                eprintln!("dist: [--dl URL] [--relay URL] [--portal URL] [--pages ORIGINS]");
                return ExitCode::FAILURE;
            }
        }
    }
    // (a portal is `<name>.<the portal's host>`: its scheme, its host, and its port if it names one)
    let Some((scheme, host)) = portal.trim_end_matches('/').split_once("://") else {
        eprintln!("dist: --portal {portal}: a URL, as https://portal.example.org/");
        return ExitCode::FAILURE;
    };
    let root = root();
    let version = match sdk_version(&root) {
        Some(v) => v,
        None => {
            eprintln!("dist: packages/sdk/package.json has no version");
            return ExitCode::FAILURE;
        }
    };
    if let Err(missing) = check_inputs(&root) {
        eprintln!("dist: {missing}");
        return ExitCode::FAILURE;
    }
    let assets = format!("{dl}{version}/modules/");
    let prepared = format!("{dl}{version}/prepared/");
    let webviews = format!("{scheme}://{{{{uuid}}}}.{host}/__tidemark/webview/");
    let env = [
        ("VITE_TIDEMARK_ASSETS", assets.as_str()),
        ("VITE_TIDEMARK_PREPARED", prepared.as_str()),
        ("VITE_TIDEMARK_RELAY", relay.as_str()),
        ("VITE_TIDEMARK_PORTAL", portal.as_str()),
        ("VITE_TIDEMARK_WEBVIEWS", webviews.as_str()),
        ("VITE_PORTAL_PAGES", pages.as_str()),
    ];
    for dir in ["apps/vm", "apps/play", "packages/portal"] {
        if !pnpm_build(&root, dir, &env) {
            return ExitCode::FAILURE;
        }
    }

    let out = root.join("target/dist");
    let _ = std::fs::remove_dir_all(&out);
    let vm = out.join("pages/vm");
    let play = out.join("pages/play");
    copy_tree(&root.join("target/vm"), &vm, &|_| true);
    copy_tree(&root.join("target/play"), &play, &|_| true);
    // (the editor's workbench: Code OSS's web build)
    copy_tree(
        &root.join("apps/play/public/code-oss"),
        &play.join("code-oss"),
        &|_| true,
    );
    std::fs::write(vm.join("_headers"), HEADERS).expect("write _headers");
    std::fs::write(play.join("_headers"), format!("{HEADERS}{EDITOR_HEADERS}")).expect("write _headers");
    for (site, dir) in [(&vm, "apps/vm"), (&play, "apps/play")] {
        let bundled = match crate::notices::npm(&root, dir) {
            Ok(text) => text,
            Err(why) => {
                eprintln!("dist: {why}");
                return ExitCode::FAILURE;
            }
        };
        let editor = if dir == "apps/play" {
            "The editor's workbench is Code OSS (MIT): its license and third-party notices are code-oss/LICENSE.txt and \
             code-oss/ThirdPartyNotices.txt. The demos' machines run Debian 13 (the Docker demo's also holds nginx's \
             official image, on Alpine Linux): each package's license is in the machine's /usr/share/doc/<package>/\
             copyright, and Debian's sources are at https://sources.debian.org/.\n\n"
        } else {
            ""
        };
        let text = format!(
            "This site is Tidemark's (https://github.com/tidemarksh/tidemark), under the MIT license or the Apache \
             License 2.0, at your option; both texts follow. The machines' modules, firmware and kernels are served \
             from {assets} with their notices: THIRD-PARTY-NOTICES.txt there (the Rust they are built with), and \
             NOTICE.txt beside the firmware, the kernels and the GPU renderers.\n\n{editor}== Tidemark: \
             LICENSE-MIT\n\n{}\n\n== Tidemark: LICENSE-APACHE\n\n{}\n\n== The npm packages bundled into the \
             pages\n\n{bundled}",
            std::fs::read_to_string(root.join("LICENSE-MIT"))
                .unwrap_or_default()
                .trim_end(),
            std::fs::read_to_string(root.join("LICENSE-APACHE"))
                .unwrap_or_default()
                .trim_end(),
        );
        std::fs::write(site.join("licenses.txt"), text).expect("write licenses.txt");
    }
    copy_tree(&root.join("target/portal"), &out.join("portal"), &|_| true);
    // (the editor's webviews: each on an origin of its own, `<hash>.portal.<domain>`)
    copy_tree(
        &root.join("apps/play/public/code-oss/out/vs/workbench/contrib/webview/browser/pre"),
        &out.join("portal/webview"),
        &|_| true,
    );
    let files = out.join("dl").join(&version);
    // (the modules served, not what was put beside them by hand while measuring)
    copy_tree(&root.join(MODULES), &files.join("modules"), &|p| {
        !p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("tmp-"))
    });
    for name in PREPARED {
        copy_tree(
            &root.join("apps/play/public/prepared").join(name),
            &files.join("prepared").join(name),
            &|_| true,
        );
    }

    let mut ok = true;
    for site in [&vm, &play] {
        let (count, bytes, over) = survey(site);
        println!(
            "{}: {count} files, {} MiB",
            site.strip_prefix(&root).unwrap().display(),
            bytes >> 20
        );
        for (p, size) in &over {
            eprintln!(
                "  {} is {} MiB: the static host takes files up to 25 MiB",
                p.strip_prefix(&root).unwrap().display(),
                size >> 20
            );
        }
        if !over.is_empty() || count > MAX_FILES {
            ok = false;
        }
        if count > MAX_FILES {
            eprintln!("  more than {MAX_FILES} files: the static host takes no more");
        }
    }
    let (count, bytes, _) = survey(&out.join("dl"));
    println!(
        "target/dist/dl: {count} files, {} MiB (the modules at {assets}, the prepared machines at {prepared})",
        bytes >> 20
    );
    let (count, bytes, _) = survey(&out.join("portal"));
    println!(
        "target/dist/portal: {count} files, {} KiB, for {portal} (the pages that may open portals: {pages}); the relay: \
         {relay}",
        bytes >> 10
    );
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn with_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

fn sdk_version(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("packages/sdk/package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(json["version"].as_str()?.to_string())
}

/// What the site is made of is there, or what is missing and how it is made.
fn check_inputs(root: &Path) -> Result<(), String> {
    let modules = root.join(MODULES);
    let need = [
        (modules.join("machines.json"), "cargo xtask wasm"),
        (
            modules.join("user/machines.json"),
            "cargo xtask wasm user and cargo xtask linux <isa>",
        ),
        (
            root.join("apps/play/public/code-oss/out"),
            "cargo xtask code-oss",
        ),
    ];
    for (path, how) in need {
        if !path.exists() {
            return Err(format!("{} is missing ({how})", path.display()));
        }
    }
    let kinds: Vec<String> = serde_json::from_str(
        &std::fs::read_to_string(modules.join("machines.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    for kind in kinds {
        if !modules.join(&kind).join("firmware/code.fd").exists() {
            return Err(format!(
                "{kind}'s firmware is missing (cargo xtask firmware {kind})"
            ));
        }
    }
    for name in PREPARED {
        if !root
            .join("apps/play/public/prepared")
            .join(name)
            .join("machine.json")
            .exists()
        {
            return Err(format!(
                "the prepared machine {name} is missing (pnpm prepare-{name} in apps/play)"
            ));
        }
    }
    Ok(())
}

fn pnpm_build(root: &Path, dir: &str, env: &[(&str, &str)]) -> bool {
    let status = Command::new("pnpm")
        .current_dir(root.join(dir))
        .arg("build")
        .envs(env.iter().copied())
        .status();
    match status {
        Ok(s) if s.success() => true,
        Ok(s) => {
            eprintln!("dist: pnpm build in {dir} failed ({s})");
            false
        }
        Err(e) => {
            eprintln!("dist: pnpm (in nix develop .#web): {e}");
            false
        }
    }
}

/// `from` into `to` (made anew), following links, the files `keep` takes (at each level).
fn copy_tree(from: &Path, to: &Path, keep: &dyn Fn(&Path) -> bool) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("create {}: {e}", to.display()));
    let entries =
        std::fs::read_dir(from).unwrap_or_else(|e| panic!("read {}: {e}", from.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if !keep(&path) {
            continue;
        }
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target, keep);
        } else {
            std::fs::copy(&path, &target)
                .unwrap_or_else(|e| panic!("copy {}: {e}", path.display()));
        }
    }
}

/// A tree's files, their bytes, and those over the static host's size.
fn survey(dir: &Path) -> (usize, u64, Vec<(PathBuf, u64)>) {
    let (mut count, mut bytes, mut over) = (0, 0, Vec::new());
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(m) = p.metadata() {
                count += 1;
                bytes += m.len();
                if m.len() > MAX_FILE {
                    over.push((p, m.len()));
                }
            }
        }
    }
    (count, bytes, over)
}
