# Toolchain

Tools are pinned in `flake.nix`. Builds use whatever is on `PATH`, so you don't need Nix if you have the same
versions.

## `cargo xtask`

| Command                 | Builds                                                                  |
| ----------------------- | ----------------------------------------------------------------------- |
| `wasm`                  | machine, engine and GPU renderer modules, into `packages/webui/public/` |
| `wasm engine`           | engine modules                                                          |
| `wasm user`             | engine modules and the light machine devices module                     |
| `firmware [kind]`       | UEFI firmware                                                           |
| `third-party [project]` | virglrenderer and Mesa                                                  |
| `linux [isa]`           | light machine kernels                                                   |
| `bindings`              | the `*-sys` crates' bindings                                            |

Build paths are stripped from the output.

## `third_party`

Each project is fetched at a fixed commit, patched, and built by `cargo xtask`.

| Project         | Used for                    | Our changes            |
| --------------- | --------------------------- | ---------------------- |
| `edk2`          | UEFI firmware               | none                   |
| `virglrenderer` | OpenGL and Vulkan renderers | access to guest memory |
| `mesa`          | Vulkan runtime and NIR      | build settings         |
| `llvm`          | wasm-ld for the kernel      | linker script support  |
| `linux`         | the light machine kernel    | see [user.md](user.md) |
