//! `cargo xtask virgl`: virglrenderer, the guest's OpenGL renderer, built to wasm with Emscripten for the machine tab's
//! GPU worker (design/gpu-ja.md 8). Both are fetched at fixed commits into target/; our own build inputs (the
//! configuration, a small epoxy, the glue, the stubs for what WebGL2 lacks) are in virgl/.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;

use crate::{root, run};

/// The Emscripten SDK: its release 7.0.1 (2026-11-21).
const EMSDK_COMMIT: &str = "a7c808831a666cc903fedb906c171a718cd97341";
const EMSCRIPTEN_VERSION: &str = "7.0.1";
/// virglrenderer: its tag 1.3.0.
const VIRGL_COMMIT: &str = "ca50e008863837e094747a69974dde3ae148aeaa";
const VIRGL_WHAT: &str = "1.3.0";

/// What of virglrenderer goes into the renderer (meson's lists in src/meson.build, src/mesa and src/gallium, without
/// Venus, the DRM renderers, video, EGL, GLX, GBM and the render server).
const SOURCES: [&str; 39] = [
    "src/mesa/util/bitscan.c",
    "src/mesa/util/hash_table.c",
    "src/mesa/util/os_file.c",
    "src/mesa/util/os_misc.c",
    "src/mesa/util/ralloc.c",
    "src/mesa/util/u_cpu_detect.c",
    "src/mesa/util/u_debug.c",
    "src/mesa/util/u_math.c",
    "src/gallium/auxiliary/util/u_format.c",
    "src/gallium/auxiliary/util/u_texture.c",
    "src/gallium/auxiliary/util/u_hash_table.c",
    "src/gallium/auxiliary/util/u_debug_describe.c",
    "src/gallium/auxiliary/cso_cache/cso_cache.c",
    "src/gallium/auxiliary/cso_cache/cso_hash.c",
    "src/gallium/auxiliary/tgsi/tgsi_dump.c",
    "src/gallium/auxiliary/tgsi/tgsi_build.c",
    "src/gallium/auxiliary/tgsi/tgsi_scan.c",
    "src/gallium/auxiliary/tgsi/tgsi_info.c",
    "src/gallium/auxiliary/tgsi/tgsi_parse.c",
    "src/gallium/auxiliary/tgsi/tgsi_text.c",
    "src/gallium/auxiliary/tgsi/tgsi_strings.c",
    "src/gallium/auxiliary/tgsi/tgsi_sanity.c",
    "src/gallium/auxiliary/tgsi/tgsi_iterate.c",
    "src/gallium/auxiliary/tgsi/tgsi_util.c",
    "src/virgl_context.c",
    "src/virgl_fence.c",
    "src/virgl_resource.c",
    "src/virgl_util.c",
    "src/vrend/iov.c",
    "src/vrend/vrend_blitter.c",
    "src/vrend/vrend_debug.c",
    "src/vrend/vrend_decode.c",
    "src/vrend/vrend_formats.c",
    "src/vrend/vrend_object.c",
    "src/vrend/vrend_renderer.c",
    "src/vrend/vrend_shader.c",
    "src/vrend/vrend_tweaks.c",
    "src/vrend/vrend_winsys.c",
    "src/virglrenderer.c",
];

/// Our own sources, in virgl/.
const OURS: [&str; 5] = ["tm_virgl.c", "vctx.c", "epoxy.c", "heap.c", "missing.c"];

/// What the GPU worker calls.
const EXPORTS: [&str; 28] = [
    "tm_virgl_init",
    "tm_virgl_switch_stats",
    "tm_virgl_present",
    "tm_virgl_base",
    "tm_virgl_end",
    "tm_virgl_take_fences",
    "tm_virgl_log_level",
    "virgl_renderer_poll",
    "virgl_renderer_get_cap_set",
    "virgl_renderer_fill_caps",
    "virgl_renderer_context_create",
    "virgl_renderer_context_destroy",
    "virgl_renderer_resource_create",
    "virgl_renderer_resource_unref",
    "virgl_renderer_resource_attach_iov",
    "virgl_renderer_resource_detach_iov",
    "virgl_renderer_ctx_attach_resource",
    "virgl_renderer_ctx_detach_resource",
    "virgl_renderer_submit_cmd",
    "virgl_renderer_transfer_read_iov",
    "virgl_renderer_transfer_write_iov",
    "virgl_renderer_create_fence",
    "virgl_renderer_resource_get_info",
    "virgl_renderer_force_ctx_0",
    "virgl_renderer_get_cursor_data",
    "virgl_renderer_reset",
    "malloc",
    "free",
];

/// The renderer's room in the VM's memory (virgl/tm_virgl.h says the same; design/gpu-ja.md 8.1).
const BASE: u64 = 64 << 20;
const END: u64 = 256 << 20;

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

pub fn virgl() -> ExitCode {
    let root = root();
    let emsdk = root.join(format!("target/toolchain/emsdk-{EMSCRIPTEN_VERSION}"));
    let src = root.join(format!("target/virgl/virglrenderer-{}", &VIRGL_COMMIT[..8]));
    let build = root.join("target/virgl/build");
    let out = root.join("packages/webui/public/virgl");
    if !fetch(
        "fetching the Emscripten SDK",
        "https://github.com/emscripten-core/emsdk",
        EMSDK_COMMIT,
        &emsdk,
    ) || !fetch(
        "fetching virglrenderer",
        "https://gitlab.freedesktop.org/virgl/virglrenderer.git",
        VIRGL_COMMIT,
        &src,
    ) {
        return ExitCode::FAILURE;
    }
    for (dir, commit) in [(&emsdk, EMSDK_COMMIT), (&src, VIRGL_COMMIT)] {
        if head(dir) != commit {
            eprintln!(
                "{} is not at {commit}: remove it to fetch it again",
                dir.display()
            );
            return ExitCode::FAILURE;
        }
    }
    let emcc = emsdk.join("upstream/emscripten/emcc");
    if !emcc.exists() {
        let sdk = |args: &[&str]| {
            let mut c = Command::new(emsdk.join("emsdk"));
            c.current_dir(&emsdk).args(args);
            c
        };
        if !run(
            "installing Emscripten",
            &mut sdk(&["install", EMSCRIPTEN_VERSION]),
        ) || !run(
            "activating Emscripten",
            &mut sdk(&["activate", EMSCRIPTEN_VERSION]),
        ) {
            return ExitCode::FAILURE;
        }
    }
    let config = emsdk.join(".emscripten");
    let emcc_cmd = || {
        let mut c = Command::new(&emcc);
        c.env("EM_CONFIG", &config);
        c
    };

    // the files meson would make: the format table (Python with PyYAML)
    let gen_dir = build.join("gen");
    std::fs::create_dir_all(&gen_dir).expect("create target/virgl/build");
    let table = src.join("src/gallium/auxiliary/util/u_format_table.py");
    let yaml = src.join("src/gallium/auxiliary/util/u_format.yaml");
    for (file, extra) in [
        ("u_format_gen.h", Some("--enums")),
        ("u_format_table.c", None),
    ] {
        let mut c = Command::new("python3");
        c.arg(&table).arg(&yaml);
        if let Some(e) = extra {
            c.arg(e);
        }
        match c.output() {
            Ok(o) if o.status.success() => {
                std::fs::write(gen_dir.join(file), o.stdout).expect("write a generated file")
            }
            Ok(o) => {
                eprintln!(
                    "making {file} failed (it needs Python 3 with PyYAML):\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("making {file}: python3: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    // compile, a few at a time
    let ours = root.join("virgl");
    let s = |p: &str| src.join(p);
    let includes: Vec<PathBuf> = vec![
        ours.clone(),
        ours.join("include"),
        gen_dir.clone(),
        src.clone(),
        s("src"),
        s("src/gallium/include"),
        s("src/gallium/auxiliary"),
        s("src/gallium/auxiliary/util"),
        s("src/mesa"),
        s("src/mesa/compat"),
        s("src/mesa/pipe"),
        s("src/mesa/util"),
        s("src/drm"),
        s("src/drm/drm-uapi"),
        s("src/venus"),
    ];
    let mut flags: Vec<String> = [
        "-O2",
        "-sSHARED_MEMORY",
        "-fvisibility=hidden",
        "-fno-strict-aliasing",
        "-Wno-missing-field-initializers",
        "-DHAVE_CONFIG_H=1",
    ]
    .iter()
    .map(|f| f.to_string())
    .collect();
    flags.push("-imacros".into());
    flags.push(ours.join("config.h").display().to_string());
    for i in &includes {
        flags.push(format!("-I{}", i.display()));
    }
    let objects = build.join("obj");
    let _ = std::fs::remove_dir_all(&objects);
    std::fs::create_dir_all(&objects).expect("create the objects directory");
    let mut jobs: Vec<(PathBuf, PathBuf, bool)> = SOURCES
        .iter()
        .map(|p| {
            (
                s(p),
                objects.join(format!("{}.o", p.replace('/', "_"))),
                false,
            )
        })
        .collect();
    jobs.push((
        gen_dir.join("u_format_table.c"),
        objects.join("gen_u_format_table.o"),
        false,
    ));
    for f in OURS {
        jobs.push((ours.join(f), objects.join(format!("tm_{f}.o")), true));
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
                    let Some((from, to, ours)) = queue.lock().unwrap().pop() else {
                        return;
                    };
                    let mut c = emcc_cmd();
                    c.args(&flags);
                    if ours {
                        // (our files are ours: every warning counts, but parameters the callbacks do not use are fine)
                        c.args(["-Wall", "-Wno-unused-parameter"]);
                    }
                    if from.ends_with("os_misc.c") {
                        // (mesa's OS detection does not know Emscripten; its libc answers sysconf as Linux's does)
                        c.args(["-DDETECT_OS_LINUX=1", "-DDETECT_OS_UNIX=1"]);
                    }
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

    // link, into the room the VM's memory leaves the renderer
    std::fs::create_dir_all(&out).expect("create packages/webui/public/virgl");
    let exports = format!(
        "[{}]",
        EXPORTS
            .iter()
            .map(|e| format!("\"_{e}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut link = emcc_cmd();
    link.arg("-O2");
    for (_, o, _) in &jobs {
        link.arg(o);
    }
    link.arg("-o")
        .arg(out.join("virgl.mjs"))
        .arg("--pre-js")
        .arg(ours.join("pre.js"))
        .args([
            "-sMODULARIZE",
            "-sEXPORT_ES6",
            "-sENVIRONMENT=worker",
            &format!("-sGLOBAL_BASE={BASE}"),
            "-sIMPORTED_MEMORY",
            "-sSHARED_MEMORY",
            &format!("-sINITIAL_MEMORY={END}"),
            "-sMAXIMUM_MEMORY=4294967296",
            "-sALLOW_MEMORY_GROWTH=0",
            "-sSTACK_SIZE=4194304",
            "-sMALLOC=dlmalloc",
            "-sMIN_WEBGL_VERSION=2",
            "-sMAX_WEBGL_VERSION=2",
            "-sFULL_ES3",
            &format!("-sEXPORTED_FUNCTIONS={exports}"),
        ]);
    if !run("linking the renderer", &mut link) {
        return ExitCode::FAILURE;
    }
    if let Err(e) = notices(&src, &emsdk, &out) {
        eprintln!("the notices: {e}");
        return ExitCode::FAILURE;
    }
    let size = |f: &str| std::fs::metadata(out.join(f)).map_or(0, |m| m.len());
    println!(
        "{}: virgl.mjs ({} bytes), virgl.wasm ({} bytes), NOTICE.txt",
        out.display(),
        size("virgl.mjs"),
        size("virgl.wasm")
    );
    ExitCode::SUCCESS
}

/// NOTICE.txt: virglrenderer's license and the notices of the files in it under other permissive licenses, and those
/// of what Emscripten links in (its runtime and libc: Emscripten's own, musl's).
fn notices(src: &Path, emsdk: &Path, out: &Path) -> std::io::Result<()> {
    let read = |p: PathBuf| {
        std::fs::read_to_string(&p)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", p.display())))
    };
    // the leading comment block of a source file, which holds its notice
    let header = |p: PathBuf| -> std::io::Result<String> {
        let text = read(p)?;
        let end = text.find("*/").map_or(text.len(), |k| k + 2);
        let lines: Vec<&str> = text[..end].lines().collect();
        Ok(lines.join("\n"))
    };
    let e = emsdk.join("upstream/emscripten");
    let mut n = format!(
        "The guest's OpenGL renderer (virgl.wasm, virgl.mjs): virglrenderer {VIRGL_WHAT} ({VIRGL_COMMIT}), built with \
         Emscripten {EMSCRIPTEN_VERSION} and the build inputs in virgl/ of Tidemark's source.\n\n"
    );
    n.push_str("== virglrenderer (MIT)\n\n");
    n.push_str(&read(src.join("COPYING"))?);
    n.push_str("\n\n== virglrenderer's src/vrend/iov.c (BSD-3-Clause)\n\n");
    n.push_str(&header(src.join("src/vrend/iov.c"))?);
    n.push_str("\n\n== virglrenderer's src/mesa/util/xxhash.h (BSD-2-Clause)\n\n");
    n.push_str(&header(src.join("src/mesa/util/xxhash.h"))?);
    n.push_str("\n\n== Emscripten's runtime (MIT, or University of Illinois/NCSA)\n\n");
    n.push_str(&read(e.join("LICENSE"))?);
    n.push_str("\n\n== musl, Emscripten's libc (MIT)\n\n");
    n.push_str(&read(e.join("system/lib/libc/musl/COPYRIGHT"))?);
    std::fs::write(out.join("NOTICE.txt"), n)
}
