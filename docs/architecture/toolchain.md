# Building

## Tools

`flake.nix` pins every tool (`flake.lock`). `nix develop` gives a shell with all of them; `nix develop .#firmware`
one with EDK2's tools. The tasks themselves use the tools on PATH and never call Nix: the same versions installed
another way work too. [CONTRIBUTING.md](../../CONTRIBUTING.md) lists them.

## `cargo xtask`

`xtask` is the entry point for everything that is not a plain `cargo build`:

| Command                               | Builds                                                                                                                                                                                                                                   |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cargo xtask wasm`                    | each machine kind's module (`crates/system/wasm` with the kind's feature) and its `machine.json`, the engine's modules for each instruction set (32- and 64-bit guest memory), the GPU renderers' modules, into `packages/webui/public/` |
| `cargo xtask wasm engine`             | the engine's modules only                                                                                                                                                                                                                |
| `cargo xtask wasm user`               | the engine's modules and the light machines' devices module                                                                                                                                                                              |
| `cargo xtask firmware [kind]`         | the UEFI firmware of each machine kind, into `packages/webui/public/<kind>/firmware/`                                                                                                                                                    |
| `cargo xtask third-party [project]`   | the external projects the browser side links (virglrenderer and Mesa, with Emscripten), into static libraries                                                                                                                            |
| `cargo xtask linux [instruction set]` | the light machines' Linux kernel, into `target/third_party/linux/<instruction set>/`                                                                                                                                                     |
| `cargo xtask bindings`                | the `*-sys` crates' Rust bindings to the C APIs (bindgen)                                                                                                                                                                                |

Paths of the machine that built them are kept out of what is built (`--remap-path-prefix`, `-ffile-prefix-map`).

## Projects in `third_party`

Each is fetched at a fixed commit into `target/`, changed by the patches beside its `build.toml`, and built by
`cargo xtask`:

| Project         | For                                                        | Our changes                                                                         |
| --------------- | ---------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `edk2`          | the UEFI firmware of each machine kind (OVMF, ArmVirtQemu) | none: built unmodified, `<kind>.toml` holds its settings                            |
| `virglrenderer` | the guest's OpenGL and Vulkan renderers                    | the guest's memory reached as a wasm memory of its own                              |
| `mesa`          | the Vulkan runtime and NIR, under the Vulkan renderer      | build settings and headers                                                          |
| `llvm`          | the wasm-ld the light machines' kernel is linked with      | wasm-ld reads GNU ld linker scripts                                                 |
| `linux`         | the light machines' kernel                                 | our architecture (`arch/wasm`) and changes to its common parts ([user.md](user.md)) |

What is under `third_party/` is under its own project's license.
