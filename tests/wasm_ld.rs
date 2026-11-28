//! wasm-ld with our change (third_party/llvm): the linker scripts the Linux kernel places its data with. The fixtures
//! (tests/fixtures/wasm-ld/) are compiled for wasm (`CC_wasm32_wasip1`, as `nix develop` sets it, or `clang`), linked
//! by the wasm-ld on PATH with linux.lds, and run in Node.js (run.mjs), which prints what the script's symbols say.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/wasm-ld")
}

fn run(what: &str, cmd: &mut Command) -> Output {
    cmd.output()
        .unwrap_or_else(|e| panic!("{what}: {e} (`nix develop` has it)"))
}

/// The objects of the fixtures, for wasm32 or for a 64-bit shared memory (as the kernel's).
fn objects(wasm64: bool) -> (PathBuf, Vec<PathBuf>) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(if wasm64 {
        "wasm-ld-64"
    } else {
        "wasm-ld-32"
    });
    std::fs::create_dir_all(&dir).unwrap();
    let cc = std::env::var("CC_wasm32_wasip1").unwrap_or_else(|_| "clang".into());
    let mut objs = Vec::new();
    for name in ["a", "b", "main", "gone", "uses_gone", "both", "as_function"] {
        let o = dir.join(format!("{name}.o"));
        let mut cmd = Command::new(&cc);
        cmd.arg(if wasm64 {
            "--target=wasm64-unknown-unknown"
        } else {
            "--target=wasm32-unknown-unknown"
        })
        .args(["-O2", "-nostdlib", "-c"]);
        if wasm64 {
            cmd.args(["-matomics", "-mbulk-memory"]);
        }
        let out = run(
            "the C compiler",
            cmd.arg(fixtures().join(format!("{name}.c")))
                .arg("-o")
                .arg(&o),
        );
        assert!(
            out.status.success(),
            "{name}.c: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        objs.push(o);
    }
    (dir, objs)
}

/// Link `objs` (by their names) with `args`; the linker's output and the module.
fn link(
    dir: &Path,
    objs: &[PathBuf],
    pick: &[&str],
    args: &[&str],
    wasm64: bool,
) -> (Output, PathBuf) {
    let module = dir.join(format!("{}.wasm", pick.join("-")));
    let mut cmd = Command::new("wasm-ld");
    cmd.arg("--no-entry").args(args).arg("-o").arg(&module);
    if wasm64 {
        cmd.args([
            "-mwasm64",
            "--shared-memory",
            "--import-memory",
            "--max-memory=16777216",
        ]);
    }
    for p in pick {
        cmd.arg(objs.iter().find(|o| o.file_stem().unwrap() == *p).unwrap());
    }
    let help = run("wasm-ld", Command::new("wasm-ld").arg("--help"));
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("--script"),
        "the wasm-ld on PATH does not read linker scripts: `nix develop` has the one with third_party/llvm's change"
    );
    (run("wasm-ld", &mut cmd), module)
}

/// What the linker said, with the objects named without their directory.
fn messages(dir: &Path, out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).replace(&format!("{}/", dir.display()), "")
}

fn script() -> String {
    fixtures().join("linux.lds").display().to_string()
}

fn values(module: &Path) -> serde_json::Value {
    let out = run(
        "node",
        Command::new("node")
            .arg(fixtures().join("run.mjs"))
            .arg(module),
    );
    assert!(
        out.status.success(),
        "run.mjs: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn places_as_linux(wasm64: bool) {
    let (dir, objs) = objects(wasm64);
    let s = script();
    let (out, module) = link(
        &dir,
        &objs,
        &["a", "b", "main"],
        &["--export-all", "--script", &s, "--orphan-handling=warn"],
        wasm64,
    );
    let err = messages(&dir, &out);
    assert!(out.status.success(), "{err}");
    // the orphan, and nothing else, is reported
    assert_eq!(
        err.trim(),
        "wasm-ld: warning: b.o:(.mystery) is being placed in '.mystery'"
    );
    let v = values(&module);
    // initcalls by level (1, then 6), within a level in the order of the objects
    assert_eq!(v["run"], 1_10_06_60);
    // exported symbols sorted by name (SORT)
    assert_eq!(v["ksyms"], 123);
    // per-CPU data sorted by alignment (SORT_BY_ALIGNMENT): the 64-byte aligned one first
    assert_eq!(v["percpu_big"], 0);
    assert_eq!(v["percpu_size"], 16);
    // 8192 + 16 ints + 1 int, aligned to 8
    assert_eq!(v["bss_size"], 8264);
    // a symbol assigned another one's value
    assert_eq!(v["jif"], 42);
    // one boot parameter: a pointer
    assert_eq!(v["params"], if wasm64 { 8 } else { 4 });
    assert_eq!(v["sdata"], 8192);
}

#[test]
fn places_as_linux_in_a_32_bit_memory() {
    places_as_linux(false);
}

#[test]
fn places_as_linux_in_a_64_bit_shared_memory() {
    places_as_linux(true);
}

#[test]
fn keeps_what_keep_keeps_through_gc_and_takes_groups() {
    let (dir, objs) = objects(false);
    let s = script();
    let (out, module) = link(
        &dir,
        &objs,
        &["a", "b", "main", "gone"],
        &[
            "--export=run",
            "--export=ksyms",
            "--script",
            &s,
            // (as Linux's link passes them: they change nothing)
            "--start-group",
            "--end-group",
        ],
        false,
    );
    assert!(out.status.success(), "{}", messages(&dir, &out));
    let v = values(&module);
    assert_eq!(v["run"], 1_10_06_60);
    assert_eq!(v["ksyms"], 123);
}

#[test]
fn refuses_what_it_should() {
    let (dir, objs) = objects(false);
    let s = script();
    let fails = |pick: &[&str], args: &[&str], want: &str| {
        let (out, _) = link(&dir, &objs, pick, args, false);
        let err = messages(&dir, &out);
        assert!(
            !out.status.success() && err.contains(want),
            "{args:?}: {err}"
        );
    };
    // a reference into what /DISCARD/ took
    fails(
        &["a", "b", "main", "gone", "uses_gone"],
        &["--export=use_gone", "--script", &s],
        "uses_gone.o:(use_gone) refers to gone, which is in .exit.data of gone.o, taken out by /DISCARD/",
    );
    // a symbol defined twice
    fails(
        &["a", "b", "main", "both"],
        &["--export-all", "--script", &s],
        "the symbol _sdata is defined both by the linker script and by both.o",
    );
    // an address for what is not data
    fails(
        &["a", "b", "as_function"],
        &["--export=call_sdata", "--script", &s],
        "the linker script assigns an address to _sdata, which as_function.o uses as something that is not data",
    );
    // an orphan, when orphans are errors
    fails(
        &["a", "b", "main"],
        &["--export-all", "--script", &s, "--orphan-handling=error"],
        "b.o:(.mystery) is being placed in '.mystery'",
    );
    // a failing assertion
    let failing = dir.join("failing.lds");
    std::fs::write(
        &failing,
        std::fs::read_to_string(&s)
            .unwrap()
            .replace("SIZEOF(.data..percpu) > 0", "SIZEOF(.data..percpu) > 1000"),
    )
    .unwrap();
    fails(
        &["a", "b", "main"],
        &["--export-all", "--script", &failing.display().to_string()],
        "no per-CPU data",
    );
    // what it does not do, said so
    let byte = dir.join("byte.lds");
    std::fs::write(&byte, "SECTIONS { .data : { BYTE(0) *(.data) } }\n").unwrap();
    fails(
        &["a"],
        &["--script", &byte.display().to_string()],
        "BYTE is not supported in a wasm linker script",
    );
    fails(
        &["a"],
        &["-r", "--script", &s],
        "--script is not supported with -r",
    );
}
