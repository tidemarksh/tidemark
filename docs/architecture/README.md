# Architecture

```
apps/vm                         the app
packages/system    machines (system)   packages/user    light machines (user)
crates/system                          crates/user
packages/machine                       what the PC and light machines share: configuration, the places of their files
crates/io, packages/io                 devices, GPU, networks, relay (shared)
crates/engine, packages/engine         the engine
```

The engine supports x86-64, AArch64 and RISC-V ([adding-an-instruction-set.md](adding-an-instruction-set.md)).

The code calls the two products `system` and `user`, as QEMU names its two modes. The app calls `user` machines
_light machines_.

## Pages

| Page                                                         | Covers                                                                            |
| ------------------------------------------------------------ | --------------------------------------------------------------------------------- |
| [engine.md](engine.md)                                       | the engine's boundary, guest memory, the dispatcher, translation, compiling ahead |
| [x86_64.md](x86_64.md)                                       | the x86-64 CPU and its translation                                                |
| [aarch64.md](aarch64.md)                                     | the AArch64 CPU and its translation                                               |
| [riscv64.md](riscv64.md)                                     | the RISC-V CPU and its translation                                                |
| [machines.md](machines.md)                                   | machine kinds, firmware, scheduling, Suspend                                      |
| [devices.md](devices.md)                                     | PCI, virtio and other devices, disk images                                        |
| [gpu.md](gpu.md)                                             | the screen, OpenGL and Vulkan                                                     |
| [network.md](network.md)                                     | virtual networks and the relay                                                    |
| [user.md](user.md)                                           | light machines and their Linux kernel                                             |
| [web.md](web.md)                                             | workers, memories and storage in the page                                         |
| [toolchain.md](toolchain.md)                                 | Nix, `cargo xtask`, `third_party`                                                 |
| [testing.md](testing.md)                                     | the tests                                                                         |
| [adding-an-instruction-set.md](adding-an-instruction-set.md) | adding RISC-V                                                                     |

## Directories

| Path                                  | Contents                                                                                              |
| ------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| `crates/engine/api`                   | the interface between the engine and a product                                                        |
| `crates/engine/memory`                | guest memory                                                                                          |
| `crates/engine/core`                  | dispatcher, translation threads, store of built modules                                               |
| `crates/engine/cpu/<isa>`             | a CPU: state, semantics, system part, translation                                                     |
| `crates/engine/wasm`                  | the engine as a wasm module, one per instruction set                                                  |
| `crates/io/devices`                   | devices, PCI, device tree, qcow2                                                                      |
| `crates/io/gpu`                       | GPU renderers and their bindings                                                                      |
| `crates/io/netstack`                  | DHCP, DNS and gateway of a virtual network                                                            |
| `crates/io/net-host`                  | network cards on the page's networks                                                                  |
| `crates/io/relay`, `relay-proto`      | the relay server and the Wisp protocol                                                                |
| `crates/io/download`, `download-wasm` | downloads through the relay                                                                           |
| `crates/system/machine`               | what every machine kind provides                                                                      |
| `crates/system/vmm`                   | processor threads and the files thread                                                                |
| `crates/system/platform/<kind>`       | a machine kind (`x86_64-q35`, `aarch64-virt`, `riscv64-virt`)                                                       |
| `crates/system/wasm`                  | the machine as a wasm module, one per kind                                                            |
| `crates/user/wasm`                    | the light machines' devices as a wasm module                                                          |
| `packages/engine`                     | the engine's JavaScript                                                                               |
| `packages/io/display`                 | screen, input, GPU worker                                                                             |
| `packages/io/net`                     | the network thread                                                                                    |
| `packages/machine`                    | what the PC and light machines share: the machine's interface, configuration, the places of its files |
| `packages/system`                     | machines: workers on the machine kind's module, disk image tools                                      |
| `packages/user`                       | light machines                                                                                        |
| `packages/sdk`                        | the SDK: machines in a page or in Node.js, and the `tidemark` command                                 |
| `apps/vm`                             | the app                                                                                               |
| `packages/portal`                     | the portal's site: a guest's web server in a tab of its own                                                  |
| `third_party/<project>`               | EDK2, Mesa, virglrenderer, LLVM, Linux, and our patches                                               |
| `tests`                               | golden, native, browser and light machine tests                                                       |
| `tools`                               | `tm-run` and a wasmtime host for translated code                                                      |
| `xtask`                               | `cargo xtask`                                                                                         |

## Rules

- Dependencies go one way, and Cargo enforces it. `crates/engine` depends on nothing else in the project.
  `crates/io` depends only on the engine's `api` and `memory`. `crates/system` and `crates/user` don't depend on
  each other. In TypeScript, `system` and `user` depend on `machine`, not on each other.
- The engine and the shared parts don't know which product uses them. A product's needs become engine capabilities,
  not product names.
- Instruction-set code lives in `crates/engine/cpu/<isa>`, machine-kind code in `crates/system/platform/<kind>`.
  What a kind offers the app is data (`machine.json`), so the app has no per-kind code.
