//! The Linux kernel for wasm (the program product's: third_party/linux), booted in Node.js by tests/user/boot.mjs on
//! one CPU. It needs the kernels built (`cargo xtask linux x86_64`, into target/third_party/linux/x86_64/): as for a
//! machine, a guest's memory of at most 4 GiB is a 32-bit memory with vmlinux.wasm, a larger one a 64-bit memory with
//! vmlinux-64.wasm.

use std::path::Path;
use std::process::Command;

/// Boot a machine of `mib` MiB; what its console said.
fn boot(mib: u32) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = root.join("target/third_party/linux/x86_64");
    assert!(
        dir.join("vmlinux.wasm").exists() && dir.join("vmlinux-64.wasm").exists(),
        "{}: build the kernels with `cargo xtask linux x86_64`",
        dir.display()
    );
    let out = Command::new("node")
        .arg(root.join("tests/user/boot.mjs"))
        .arg(&dir)
        .arg(mib.to_string())
        .arg("keep_bootcon")
        .output()
        .expect("run node (`nix develop` has it)");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What every boot says, as far as the first task switch (which comes with the next step: JavaScript Promise
/// Integration); `memory` is the line of the guest's memory, `pages` how many pages Linux has.
fn boots_as_far_as_the_first_task_switch(console: &str, kernel: &str, memory: &str, pages: &str) {
    let has = |what: &str| {
        assert!(
            console.contains(what),
            "{what:?} is not in the console:\n{console}"
        );
    };
    has(kernel);
    // the release, who built it and when do not depend on the machine that built it
    has("Linux version 7.3.6 (tidemark@tidemark) (clang version 21.1.8, LLD 21.1.8) #1 ");
    has("printk: legacy bootconsole [wasmboot0] enabled");
    has("Kernel command line: keep_bootcon");
    // all of the guest's memory, at its physical addresses
    has(memory);
    has(&format!(
        "Built 1 zonelists, mobility grouping on.  Total pages: {pages}"
    ));
    // the page's clock
    has("clocksource: wasm: mask: 0xffffffffffffffff");
    has("VFS: Finished mounting rootfs on nullfs");
    has("[host] the kernel stopped: Error: the kernel switches tasks: not yet");
    has("__switch_to");
    has("rest_init");
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_in_a_32_bit_memory() {
    boots_as_far_as_the_first_task_switch(
        &boot(256),
        "[host] vmlinux.wasm on a 32-bit memory of 256 MiB",
        "  Normal   [mem 0x0000000000000000-0x000000000fffffff]",
        "65536",
    );
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_in_all_of_a_32_bit_memory() {
    boots_as_far_as_the_first_task_switch(
        &boot(4096),
        "[host] vmlinux.wasm on a 32-bit memory of 4096 MiB",
        "  Normal   [mem 0x0000000000000000-0x00000000ffffffff]",
        "1048576",
    );
}

#[test]
#[ignore = "needs the kernels built: cargo xtask linux x86_64"]
fn boots_in_a_64_bit_memory_past_4_gib() {
    boots_as_far_as_the_first_task_switch(
        &boot(4608),
        "[host] vmlinux-64.wasm on a 64-bit memory of 4608 MiB",
        "  Normal   [mem 0x0000000000000000-0x000000011fffffff]",
        "1179648",
    );
}
