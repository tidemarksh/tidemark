# Contributing

[docs/architecture](docs/architecture/README.md) explains how the project is built, area by area; read the part
you change.

## Tools

Every tool is pinned in `flake.nix` and `flake.lock`: `nix develop` gives a shell with all of them, and
`nix develop .#firmware` one with what builds the firmware. The tasks use the tools on PATH and never call Nix, so the
same versions installed another way work too:

- Rust as `rust-toolchain.toml` names it, Node.js 26, pnpm as `package.json` names it (`packageManager`), Python 3
  with PyYAML, git.
- Emscripten as `third_party/virglrenderer/build.toml` names it (the GPU renderers).
- EDK2's tools as `third_party/edk2/<kind>.toml` lists them (the firmware).
- LLVM 21's wasm-ld with the change in `third_party/llvm` (it reads linker scripts), Binaryen and bc (the light
  machines' Linux kernel).
- For the tests: Chromium (`TM_CHROMIUM` names another), qemu-img, qemu-aarch64 and clang.

## Building

```
nix develop
pnpm install
cargo xtask wasm          # each machine kind's module (with machine.json), the engine's and the GPU renderers', into
                          # packages/webui/public/
cargo xtask wasm engine   # only the engine's modules
cargo xtask wasm user     # the engine's modules and the light machines' devices module
nix develop .#firmware --command cargo xtask firmware   # the UEFI firmware, into packages/webui/public/<kind>/firmware/
cargo xtask third-party   # the external projects (virglrenderer, with Emscripten), into static libraries in target/
cargo xtask linux         # the light machines' Linux kernel, for each instruction set
pnpm dev                  # the app's development server
pnpm build                # the app's static files, into target/webui
```

`tools/run` (`tm-run`) runs a machine of any kind on the terminal, interpreted or translated (under wasmtime), for
development and the native tests.

## Checking a change

Every change:

```
cargo fmt --all
cargo test --workspace     # unit tests, and the engine's translations pinned (tests/golden.rs)
pnpm check                 # formatting, lint and type checks of the TypeScript
pnpm test
```

A change to what the engine emits changes the pinned translations on purpose:
`TM_GOLDEN_PRINT=1 cargo test -p tm-tests --test golden -- --nocapture` prints the new hashes for
`tests/golden.rs`; say in the commit why they changed.

A change to the engine or a CPU, also:

```
cargo build --release -p tm-run
TM_IMAGES=<images> cargo test -p tm-tests --test native --release -- --ignored --nocapture interp_and_translation_agree
```

which boots a kernel with the interpreter and with translated code and compares what they computed (`TM_IMAGES`
holds Debian's kernel and static busybox for each instruction set: `linux-amd64`, `busybox-amd64`, `linux-arm64`,
`busybox-arm64`). An x86 instruction's semantics are also compared with the processor the tests run on
(`crates/engine/cpu/x86_64/src/native_tests.rs`, part of `cargo test`).

The machines in a browser (`tests/browser`) and the light machines (`tests/user.rs`) have tests that need images and
take long; each file's head says what it needs. Run the ones of the area you changed.

## Code

- Comments say why, and what a reader cannot see from the code. Where a choice was measured, the comment gives the
  date and the numbers.
- No code that nothing uses, and no names for something on its way to becoming something else.
- An instruction set is named as Rust, QEMU and the guest's `uname -m` name it (`x86_64`, `aarch64`, `riscv64`); a
  machine kind is `<instruction set>-<QEMU's name of the machine>` (`x86_64-q35`, `aarch64-virt`).

## Commits

One change a commit, its message in the form `type(scope): what it does`:

- type: `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `style`, `build`, `chore`;
- scope: the area, as the history names it (`engine`, `isa-x86_64`, `isa-aarch64`, `platform`, `devices`, `gpu`,
  `user`, `linux`, `runtime`, `webui`, `browser`, ...).

The body says why, and what was measured (and how) when the change is about speed or memory.

## Questions

Open an issue.
