# Contributing

Read the [architecture](docs/architecture/README.md) page for the area you change.

## Tools

All tools are pinned in `flake.nix`. `nix develop` gives a shell with them; `nix develop .#firmware` adds EDK2's
tools. Without Nix, install the same versions:

- Rust (`rust-toolchain.toml`), Node.js 26, pnpm (`packageManager` in `package.json`), Python 3 with PyYAML
- Emscripten (`third_party/virglrenderer/build.toml`) for the GPU renderers
- LLVM 21 wasm-ld with `third_party/llvm`'s patch, Binaryen and bc for the light machines' kernel
- Chromium, qemu-img, qemu-aarch64, qemu-riscv64 and clang for the tests

## Building

```
cargo xtask wasm          # machine, engine and GPU renderer modules
cargo xtask wasm user     # engine and light machine device modules
cargo xtask firmware      # UEFI firmware (in nix develop .#firmware)
cargo xtask third-party   # virglrenderer and Mesa
cargo xtask linux         # light machine kernels
pnpm dev                  # development server
pnpm build                # static files in target/vm
```

`tm-run` (`tools/run`) runs a machine in the terminal.

## Checks

For every change:

```
cargo fmt --all
cargo test --workspace
pnpm check
pnpm test
```

If you change what the engine emits on purpose, update the hashes in `tests/golden.rs`
(`TM_GOLDEN_PRINT=1 cargo test -p tm-tests --test golden -- --nocapture` prints them) and say why in the commit.

For changes to the engine or a CPU, also run:

```
cargo build --release -p tm-run
TM_IMAGES=<images> cargo test -p tm-tests --test native --release -- --ignored --nocapture interp_and_translation_agree
```

The browser tests (`tests/browser`) and the light machine tests (`tests/user.rs`) need images and take long. Each
file's header lists what it needs. Run the ones for the area you changed.

## Code

- Comments explain why. When a choice was measured, give the date and the numbers.
- Don't leave unused code.
- Name instruction sets as Rust and QEMU do (`x86_64`, `aarch64`, `riscv64`), and machine kinds as
  `<instruction set>-<QEMU machine>` (`x86_64-q35`, `aarch64-virt`).

## Commits

One change per commit. Message: `type(scope): summary`.

- type: `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `style`, `build`, `chore`
- scope: the area (`engine`, `isa-x86_64`, `isa-aarch64`, `isa-riscv64`, `platform`, `devices`, `gpu`, `user`,
  `linux`, `runtime`, `vm`, `sdk`, `browser`, ...)

The body explains why. For performance or memory changes, include what you measured and how.

## Questions

Open an issue.
