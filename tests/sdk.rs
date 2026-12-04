//! The SDK in Node.js (packages/sdk's Node entry, from the repository's sources): a PC machine and a light machine log
//! in through cloud-init and their guest agent runs a command; a light machine is suspended to a snapshot and restored
//! from it (the guest goes on, its disk takes writes); a light machine's UDP server answers the program's datagrams
//! (`port(n).udp()`); the demos' prepared machines resume through `prepared(url)` and their servers answer. Each needs
//! the modules built (target/modules), and its images or prepared machine.

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

/// Run tests/sdk/`script` with `args` (with `home` as the program's home: where it keeps what it fetches): what it said
/// on its `RESULT` line.
fn run(script: &str, args: &[&str], home: Option<&Path>) -> serde_json::Value {
    let mut c = Command::new("node");
    c.arg("--import")
        .arg(root().join("tests/user/ts-loader.mjs"))
        .arg(root().join("tests/sdk").join(script))
        .args(args)
        // (a development build: the SDK's sources as they are)
        .env_remove("NODE_ENV")
        .stderr(std::process::Stdio::inherit());
    if let Some(h) = home {
        c.env("HOME", h);
    }
    let out = c.output().expect("run node (`nix develop` has it)");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("RESULT "))
        .unwrap_or_else(|| panic!("{script} said nothing (exit {:?}):\n{stdout}", out.status));
    let v: serde_json::Value = serde_json::from_str(line).expect("its result is JSON");
    assert!(v.get("error").is_none(), "{script}: {}", v["error"]);
    v
}

/// An image of TM_IMAGES.
fn image(name: &str) -> String {
    let dir = PathBuf::from(std::env::var("TM_IMAGES").expect("TM_IMAGES: the images' directory"));
    dir.join(name).display().to_string()
}

const DEBIAN_AMD64: &str = "debian-13-genericcloud-amd64.qcow2";

#[test]
#[ignore = "needs Debian's cloud image (TM_IMAGES) and the modules built"]
fn a_pc_machine_logs_in() {
    let r = run("login.mjs", &["x86_64-q35", &image(DEBIAN_AMD64)], None);
    assert_eq!(r["machine"], "x86_64", "{r}");
    assert!(r["login"].is_number(), "no login prompt: {r}");
    eprintln!(
        "x86_64-q35: the login prompt after {} s, the agent after {} s",
        r["login"], r["agent"]
    );
}

#[test]
#[ignore = "needs Debian's cloud image (TM_IMAGES), the light kernels and the modules built"]
fn a_light_machine_logs_in() {
    let r = run("login.mjs", &["x86_64-light", &image(DEBIAN_AMD64)], None);
    assert_eq!(r["machine"], "x86_64", "{r}");
    eprintln!(
        "x86_64-light: the login prompt after {} s, the agent after {} s",
        r["login"], r["agent"]
    );
}

#[test]
#[ignore = "needs Debian's cloud image (TM_IMAGES), the light kernels and the modules built"]
fn a_light_machine_is_restored_from_a_snapshot() {
    let r = run(
        "snapshot.mjs",
        &["x86_64-light", &image(DEBIAN_AMD64)],
        None,
    );
    let (before, after, later) = (
        r["before"].as_u64(),
        r["after"].as_u64(),
        r["later"].as_u64(),
    );
    assert!(
        before.is_some() && after >= before && later > after,
        "the guest did not go on: {r}"
    );
    assert_eq!(r["written"], "kept", "{r}");
}

#[test]
#[ignore = "needs Debian's cloud image (TM_IMAGES), the light kernels and the modules built"]
fn the_program_exchanges_datagrams_with_a_guests_udp_port() {
    let r = run("udp.mjs", &["x86_64-light", &image(DEBIAN_AMD64)], None);
    assert_eq!(
        r["answers"],
        serde_json::json!([
            { "bytes": 6, "same": true },
            { "bytes": 1005, "same": true },
            { "bytes": 1405, "same": true },
        ]),
        "each datagram back whole, as the guest's server sent it"
    );
}

/// A prepared machine of the demos (apps/play/public/prepared/<name>), resumed with what is fetched kept in a home of
/// its own (gone after).
fn resume(name: &str, port: &str, path: &str, command: Option<&str>) -> serde_json::Value {
    let dir = root().join("apps/play/public/prepared").join(name);
    assert!(
        dir.join("machine.json").exists(),
        "{} is not prepared (pnpm prepare-{name} in apps/play)",
        dir.display()
    );
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sdk-home-{name}"));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let mut args = vec![dir.to_str().unwrap(), port, path];
    args.extend(command);
    let r = run("prepared.mjs", &args, Some(&home));
    let _ = std::fs::remove_dir_all(&home);
    r
}

#[test]
#[ignore = "needs the demos' prepared machine (apps/play: pnpm prepare-demo) and the modules built"]
fn the_editors_machine_resumes() {
    let r = resume("demo", "8000", "/version", None);
    assert!(
        r["answer"]["status"].as_u64().is_some_and(|s| s < 500),
        "the editor's server: {r}"
    );
    eprintln!(
        "the editor's machine: made in {} s, its server answers {} s after",
        r["made"], r["answered"]
    );
}

#[test]
#[ignore = "needs the demos' prepared machine (apps/play: pnpm prepare-demo) and the modules built"]
fn the_docker_machine_resumes_and_runs_a_container() {
    let r = resume(
        "demo",
        "8080",
        "/",
        Some("docker run -d --rm --name web -p 8080:80 nginx:alpine"),
    );
    assert_eq!(r["ran"]["code"], 0, "docker run: {r}");
    assert_eq!(r["answer"]["status"], 200, "nginx: {r}");
    assert!(
        r["answer"]["body"]
            .as_str()
            .is_some_and(|b| b.contains("nginx")),
        "{r}"
    );
    eprintln!(
        "the Docker machine: made in {} s, nginx answers {} s after",
        r["made"], r["answered"]
    );
}
