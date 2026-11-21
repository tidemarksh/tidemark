//! The one entry point for the project's tasks: `cargo xtask <command>`.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("wasm") => wasm(),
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
         wasm   build the VM's wasm module (crates/wasm) into packages/webui/public/tidemark.wasm"
    );
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The VM as one wasm module on a shared memory, for the web UI to serve.
fn wasm() -> ExitCode {
    let root = root();
    // shared memory needs the atomics target feature in every crate, the standard library included
    let rustflags = [
        "-C target-feature=+atomics,+bulk-memory,+mutable-globals,+simd128",
        "-C link-arg=--shared-memory",
        "-C link-arg=--max-memory=4294967296",
        // every thread instantiates the module on the one memory, with its own stack and thread-local block
        "-C link-arg=--import-memory",
        "-C link-arg=--initial-memory=67108864",
        "-C link-arg=--export=__stack_pointer",
        "-C link-arg=--export=__wasm_init_tls",
        "-C link-arg=--export=__tls_size",
        "-C link-arg=--export=__tls_align",
        // translated code is put into the module's own function table
        "-C link-arg=--export-table",
        "-C link-arg=--growable-table",
    ]
    .join(" ");
    let status = Command::new("cargo")
        .current_dir(&root)
        .env("RUSTFLAGS", rustflags)
        .args([
            "build",
            "-Z",
            "build-std=std,panic_abort",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
            "-p",
            "tm-wasm",
            "--target-dir",
            "target/wasm",
        ])
        .status()
        .expect("run cargo");
    if !status.success() {
        eprintln!("the wasm build failed");
        return ExitCode::FAILURE;
    }
    let built = root.join("target/wasm/wasm32-unknown-unknown/release/tm_wasm.wasm");
    // (served by the web UI as a static file; built, never committed)
    let out = root.join("packages/webui/public");
    std::fs::create_dir_all(&out).expect("create packages/webui/public");
    std::fs::copy(&built, out.join("tidemark.wasm")).expect("copy the module");
    println!(
        "packages/webui/public/tidemark.wasm: {} bytes",
        std::fs::metadata(&built).unwrap().len()
    );
    ExitCode::SUCCESS
}
