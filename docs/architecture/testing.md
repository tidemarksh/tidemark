# Tests

| Test                                           | Checks                                                              |
| ---------------------------------------------- | ------------------------------------------------------------------- |
| unit tests                                     | each crate                                                          |
| `tests/golden.rs`                              | the wasm the engine emits for fixed functions                       |
| `tests/simd.rs`                                | x86 SIMD in wasm matches the reference                              |
| `crates/engine/cpu/x86_64/src/native_tests.rs` | x86-64-v2 instructions match the host processor                     |
| `crates/engine/cpu/aarch64/tests/qemu.rs`      | AArch64 user instructions match QEMU                                |
| `crates/engine/cpu/riscv64/tests/qemu.rs`      | RISC-V user instructions, vector ones included, match QEMU          |
| `tests/native.rs`                              | the interpreter and translated code compute the same                |
| `tests/browser/`                               | the app in Chromium: cloud images, ISOs, sizes, 3D, light machines  |
| `tests/user.rs`                                | light machines in Node.js and browsers                              |
| `tests/sdk.rs`                                 | the SDK in Node.js: logins, snapshots, the demos' prepared machines |
| `pnpm test`                                    | TypeScript                                                          |

The first five run with `cargo test --workspace`. The others need images and are ignored by default; each file's
header shows how to run it. Browser tests keep their profiles in `target/browser/`. Delete them when done: a
profile can be as large as the machine's disk.
