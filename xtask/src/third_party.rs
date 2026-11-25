//! `cargo xtask third-party [project]`: the external projects the browser side uses, each built into a static library
//! as its `third_party/<project>/build.toml` says (the project fetched at a fixed commit into target/, its port beside
//! the file, its toolchain from PATH at the version the file names: `nix develop` has it), with its notice, into
//! `target/third_party/<project>/`. Our modules link those libraries (`cargo xtask wasm`). This file knows how to
//! fetch and how to build with each kind of toolchain, not any project.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;

use serde::Deserialize;

use crate::{root, run};

#[derive(Deserialize)]
struct BuildFile {
    source: Source,
    toolchain: Toolchain,
    #[serde(default)]
    generate: Vec<Generate>,
    compile: Compile,
    #[serde(default)]
    notice: Vec<Notice>,
}

#[derive(Deserialize)]
struct Source {
    name: String,
    url: String,
    commit: String,
    about: String,
}

#[derive(Deserialize)]
struct Toolchain {
    /// the kind of toolchain: how it is found and called
    kind: String,
    /// the version it must be
    version: String,
}

/// A file the project's own build would make, made by running a command.
#[derive(Deserialize)]
struct Generate {
    out: String,
    command: Vec<String>,
}

#[derive(Deserialize)]
struct Compile {
    flags: Vec<String>,
    #[serde(default)]
    port_flags: Vec<String>,
    includes: Vec<String>,
    sources: Vec<String>,
    #[serde(default)]
    generated: Vec<String>,
    #[serde(default)]
    port: Vec<String>,
    #[serde(default)]
    per_file: Vec<PerFile>,
}

#[derive(Deserialize)]
struct PerFile {
    file: String,
    flags: Vec<String>,
}

#[derive(Deserialize)]
struct Notice {
    title: String,
    file: String,
    /// `whole`: the file; `header`: its leading comment block
    part: String,
}

/// The places a build file's paths name.
struct Places {
    source: PathBuf,
    toolchain: PathBuf,
    port: PathBuf,
    include: PathBuf,
    generated: PathBuf,
}

impl Places {
    fn expand(&self, s: &str) -> String {
        s.replace("{source}", &self.source.display().to_string())
            .replace("{toolchain}", &self.toolchain.display().to_string())
            .replace("{port}", &self.port.display().to_string())
            .replace("{include}", &self.include.display().to_string())
            .replace("{generated}", &self.generated.display().to_string())
    }
}

/// Fetch `commit` of `url` into `dir` (one commit, no history), unless it is there.
fn fetch(what: &str, url: &str, commit: &str, dir: &Path) -> bool {
    if dir.join(".git").exists() {
        return true;
    }
    std::fs::create_dir_all(dir).expect("create the source directory");
    let git = |args: &[&str]| {
        let mut c = Command::new("git");
        c.current_dir(dir).args(args);
        c
    };
    let ok = run(what, &mut git(&["init", "--quiet"]))
        && run(
            what,
            &mut git(&["fetch", "--quiet", "--depth=1", url, commit]),
        )
        && run(what, &mut git(&["checkout", "--quiet", "FETCH_HEAD"]));
    if !ok {
        let _ = std::fs::remove_dir_all(dir);
    }
    ok
}

fn head(dir: &Path) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("run git");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A toolchain from PATH, at the version the build file names: its directory (for its notices), its C compiler and
/// its archiver.
fn toolchain(root: &Path, t: &Toolchain) -> Option<(PathBuf, Command, &'static str)> {
    match t.kind.as_str() {
        "emscripten" => {
            let tools = [
                "emcc".to_string(),
                "emar".to_string(),
                "em-config".to_string(),
            ];
            if !crate::need("the Emscripten toolchain", "", &tools) {
                return None;
            }
            let out = |cmd: &str, args: &[&str]| -> Option<String> {
                let o = Command::new(cmd).args(args).output().ok()?;
                o.status
                    .success()
                    .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
            };
            let version = out("emcc", &["--version"]).unwrap_or_default();
            let first = version.lines().next().unwrap_or("");
            // ("emcc (Emscripten gcc/clang-like replacement + linker emulating GNU ld) 7.0.1-git (<commit>)": the
            // release says -git too)
            let named =
                |w: &str| w == t.version || w.strip_prefix(t.version.as_str()) == Some("-git");
            if !first.split_whitespace().any(named) {
                eprintln!(
                    "Emscripten {} is needed; emcc on PATH is: {first}",
                    t.version
                );
                return None;
            }
            let dir = PathBuf::from(out("em-config", &["EMSCRIPTEN_ROOT"])?);
            let mut c = Command::new("emcc");
            c.env("EM_CACHE", emscripten_cache(root, &t.version));
            Some((dir, c, "emar"))
        }
        other => {
            eprintln!("no toolchain of the kind {other} is known here");
            None
        }
    }
}

/// Where Emscripten keeps what it builds for this version (its libraries, its sysroot's headers): once, here.
pub(crate) fn emscripten_cache(root: &Path, version: &str) -> PathBuf {
    root.join(format!("target/third_party/emscripten-cache-{version}"))
}

/// The version of the emcc on PATH ("7.0.1"), if there is one.
pub(crate) fn emscripten_version() -> Option<String> {
    let o = Command::new("emcc").arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&o.stdout);
    // ("emcc (Emscripten gcc/clang-like replacement + linker emulating GNU ld) 7.0.1-git (<commit>)")
    let first = text.lines().next()?;
    let after = first.split(')').nth(1)?.split_whitespace().next()?;
    Some(after.trim_end_matches("-git").to_string())
}

/// The projects: the directories of third_party/ with a build.toml.
fn projects(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("third_party"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.path().join("build.toml").exists())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

pub fn third_party(only: Option<&str>) -> ExitCode {
    let root = root();
    let all = projects(&root);
    let chosen: Vec<&String> = all
        .iter()
        .filter(|p| only.is_none_or(|o| o == p.as_str()))
        .collect();
    if chosen.is_empty() {
        eprintln!(
            "no project is called {}: {}",
            only.unwrap_or(""),
            all.join(" or ")
        );
        return ExitCode::FAILURE;
    }
    for name in chosen {
        if build(&root, name) != ExitCode::SUCCESS {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn build(root: &Path, name: &str) -> ExitCode {
    let dir = root.join("third_party").join(name);
    let text = std::fs::read_to_string(dir.join("build.toml")).expect("read build.toml");
    let b: BuildFile = match toml::from_str(&text) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", dir.join("build.toml").display());
            return ExitCode::FAILURE;
        }
    };
    let src = root.join(format!(
        "target/third_party/{}-{}",
        b.source.name,
        &b.source.commit[..8]
    ));
    let work = root.join(format!("target/third_party/{name}-build"));
    let out = root.join("target/third_party").join(name);
    if !fetch(
        &format!("fetching {}", b.source.name),
        &b.source.url,
        &b.source.commit,
        &src,
    ) {
        return ExitCode::FAILURE;
    }
    if head(&src) != b.source.commit {
        eprintln!(
            "{} is not at {}: remove it to fetch it again",
            src.display(),
            b.source.commit
        );
        return ExitCode::FAILURE;
    }
    let Some((tool_dir, cc, ar)) = toolchain(root, &b.toolchain) else {
        return ExitCode::FAILURE;
    };
    let places = Places {
        source: src.clone(),
        toolchain: tool_dir,
        port: dir.join("port"),
        include: dir.join("include"),
        generated: work.join("gen"),
    };
    let cc = || {
        let mut c = Command::new(cc.get_program());
        for (k, v) in cc.get_envs() {
            if let Some(v) = v {
                c.env(k, v);
            }
        }
        c
    };

    // the files the project's own build would make
    std::fs::create_dir_all(&places.generated).expect("create the generated files' directory");
    for g in &b.generate {
        let argv: Vec<String> = g.command.iter().map(|a| places.expand(a)).collect();
        match Command::new(&argv[0]).args(&argv[1..]).output() {
            Ok(o) if o.status.success() => std::fs::write(places.generated.join(&g.out), o.stdout)
                .expect("write a generated file"),
            Ok(o) => {
                eprintln!(
                    "making {} failed:\n{}",
                    g.out,
                    String::from_utf8_lossy(&o.stderr)
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("making {}: {}: {e}", g.out, argv[0]);
                return ExitCode::FAILURE;
            }
        }
    }

    // compile, a few at a time
    let mut flags: Vec<String> = b.compile.flags.iter().map(|f| places.expand(f)).collect();
    for i in &b.compile.includes {
        flags.push(format!("-I{}", places.expand(i)));
    }
    // (no path of the machine it is built on in what it makes: `__FILE__` in assertions)
    flags.extend(crate::Hidden::of(root).cflags());
    let objects = work.join("obj");
    let _ = std::fs::remove_dir_all(&objects);
    std::fs::create_dir_all(&objects).expect("create the objects directory");
    // (source, object, extra flags)
    let mut jobs: Vec<(PathBuf, PathBuf, Vec<String>)> = Vec::new();
    for p in &b.compile.sources {
        let extra = b
            .compile
            .per_file
            .iter()
            .filter(|f| &f.file == p)
            .flat_map(|f| f.flags.clone())
            .collect();
        jobs.push((
            src.join(p),
            objects.join(format!("{}.o", p.replace('/', "_"))),
            extra,
        ));
    }
    for p in &b.compile.generated {
        jobs.push((
            places.generated.join(p),
            objects.join(format!("gen_{p}.o")),
            Vec::new(),
        ));
    }
    for p in &b.compile.port {
        jobs.push((
            places.port.join(p),
            objects.join(format!("port_{p}.o")),
            b.compile.port_flags.clone(),
        ));
    }
    let threads = std::env::var("CARGO_BUILD_JOBS")
        .ok()
        .and_then(|j| j.parse().ok())
        .unwrap_or(4usize)
        .max(1);
    let queue = Mutex::new(jobs.clone());
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((from, to, extra)) = queue.lock().unwrap().pop() else {
                        return;
                    };
                    let mut c = cc();
                    c.args(&flags).args(&extra);
                    c.arg("-c").arg(&from).arg("-o").arg(&to);
                    if !run(&format!("compiling {}", from.display()), &mut c) {
                        failed.lock().unwrap().push(from);
                    }
                }
            });
        }
    });
    if !failed.lock().unwrap().is_empty() {
        return ExitCode::FAILURE;
    }

    // the static library (anew: an archive keeps what it had)
    std::fs::create_dir_all(&out).expect("create the project's output directory");
    let lib = out.join(format!("lib{name}.a"));
    let _ = std::fs::remove_file(&lib);
    let mut archive = Command::new(ar);
    archive.arg("rcs").arg(&lib);
    for (_, o, _) in &jobs {
        archive.arg(o);
    }
    if !run(&format!("archiving {name}"), &mut archive) {
        return ExitCode::FAILURE;
    }
    if let Err(e) = notices(&b, &places, name, &out) {
        eprintln!("the notices: {e}");
        return ExitCode::FAILURE;
    }
    let listing: Vec<String> = std::fs::read_dir(&out)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| {
                    let len = e.metadata().map_or(0, |m| m.len());
                    format!("{} ({len} bytes)", e.file_name().to_string_lossy())
                })
                .collect()
        })
        .unwrap_or_default();
    println!("{}: {}", out.display(), listing.join(", "));
    ExitCode::SUCCESS
}

/// NOTICE.txt: what the build file says goes into it, under a line that says what was built from what.
fn notices(b: &BuildFile, places: &Places, name: &str, out: &Path) -> std::io::Result<()> {
    let read = |p: PathBuf| {
        std::fs::read_to_string(&p)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", p.display())))
    };
    let mut n = format!(
        "{} {} ({}), built with the {} toolchain {} and the build inputs in third_party/{name}/ of Tidemark's source.\n",
        b.source.name, b.source.about, b.source.commit, b.toolchain.kind, b.toolchain.version
    );
    for notice in &b.notice {
        let text = read(PathBuf::from(places.expand(&notice.file)))?;
        let part = match notice.part.as_str() {
            // the leading comment block of a source file, which holds its notice
            "header" => {
                let end = text.find("*/").map_or(text.len(), |k| k + 2);
                text[..end].lines().collect::<Vec<_>>().join("\n")
            }
            _ => text,
        };
        n.push_str(&format!("\n== {}\n\n{}\n", notice.title, part.trim_end()));
    }
    std::fs::write(out.join("NOTICE.txt"), n)
}
