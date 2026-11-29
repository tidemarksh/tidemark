# How tidemark is built

The project is an engine (a library) and two products built on it, with the input and output they share between
them:

```
packages/webui          the app: the machine list, the machine's screen
   |
packages/runtime        machines (system)          packages/user     light machines (user)
crates/system/*         a whole OS on a PC or      crates/user/*     Linux programs on a Linux kernel built for
                        an Arm board                                 wasm (third_party/linux)
   |                                                  |
crates/io/*, packages/display, packages/net: devices, GPU renderers, networks, the relay (both products)
   |
crates/engine/*, packages/engine: the engine (a library): guest memory, CPUs, translation to wasm
```

`system` and `user` are the products' names in the code, as QEMU names its two kinds of emulation: `system` runs a
whole machine, its operating system included; `user` runs programs only, under an operating system the processors do
not run. The app calls a `user` machine a _light machine_.

## The areas

| File                                                         | Covers                                                                                                                                                                               |
| ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [engine.md](engine.md)                                       | the engine: its boundary with a product, guest memory, the dispatcher, units and their slots, translating and compiling ahead, the store of built modules, dropping what is not used |
| [x86_64.md](x86_64.md)                                       | the x86-64 CPU: its state, instructions' semantics, the system part, the reference and the block interpreter, translation, CPU models                                                |
| [aarch64.md](aarch64.md)                                     | the AArch64 CPU, the same parts                                                                                                                                                      |
| [machines.md](machines.md)                                   | the system product: machine kinds (q35, virt), the firmware, the scheduler of processors and devices, saving a machine                                                               |
| [devices.md](devices.md)                                     | the devices both products use: PCI and its ECAM window, virtio, disks and their images                                                                                               |
| [gpu.md](gpu.md)                                             | screens, and 3D: the guest's OpenGL through VirGL, its Vulkan through Venus, the GPU worker                                                                                          |
| [network.md](network.md)                                     | virtual networks in the browser, and the internet through the relay                                                                                                                  |
| [user.md](user.md)                                           | light machines: the Linux kernel for wasm, its contract with the engine, the devices and the page                                                                                    |
| [web.md](web.md)                                             | the page: workers and memories, storage, the app                                                                                                                                     |
| [toolchain.md](toolchain.md)                                 | building: Nix, `cargo xtask`, the projects in `third_party`                                                                                                                          |
| [testing.md](testing.md)                                     | the tests and how to run them                                                                                                                                                        |
| [adding-an-instruction-set.md](adding-an-instruction-set.md) | what a new instruction set (RISC-V) needs, in which order                                                                                                                            |

## The directories

| Path                                    | Contents                                                                                                                                                                                                                           |
| --------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/engine/api`                     | The boundary between the engine and a product that runs on it                                                                                                                                                                      |
| `crates/engine/memory`                  | Guest memory, and the one port through which everything outside the engine touches it                                                                                                                                              |
| `crates/engine/core`                    | The engine: the dispatcher, the threads that translate and compile ahead, translations shared between processors, the making of translated code, its tables                                                                        |
| `crates/engine/cpu/<instruction set>`   | A CPU: decoding, the instructions' meaning, the reference and the interpreter of decoded blocks, the system part (page tables, privileged instructions, exceptions), its translation to wasm                                       |
| `crates/engine/wasm`                    | The engine as one wasm module per instruction set, which a product's module runs on                                                                                                                                                |
| `crates/io/devices`                     | Devices: serial ports, RTCs, AHCI, virtio (block, SCSI, network, console, input, GPU), the PCI bus with its ECAM window and INTx lines, the device tree, disk images (qcow2)                                                       |
| `crates/io/gpu`                         | What runs in the GPU worker: the agreement between device and renderers (`link`), the guest OpenGL (`virgl`) and Vulkan (`venus`, `vulkan`, `wgsl`) renderers, the C APIs they call (`*-sys`, generated by `cargo xtask bindings`) |
| `crates/io/netstack`                    | The services of a virtual network (DHCP, DNS, the gateway)                                                                                                                                                                         |
| `crates/io/net-host`                    | A machine's network cards on the page's networks and the relay: the devices' side of the network thread                                                                                                                            |
| `crates/io/relay`, `relay-proto`        | The relay server (it runs outside the browser) and the protocol spoken with it                                                                                                                                                     |
| `crates/io/download`, `download-wasm`   | Downloads through the relay (TLS and HTTP), and their wasm module for the page                                                                                                                                                     |
| `crates/system/machine`                 | What every machine kind provides                                                                                                                                                                                                   |
| `crates/system/vmm`                     | Running a machine of any kind: when to run the processors, look at the devices, wait                                                                                                                                               |
| `crates/system/platform/<machine kind>` | A machine kind: the x86-64 PC (QEMU's q35), QEMU's AArch64 `virt` board                                                                                                                                                            |
| `crates/system/wasm`                    | The machine as one wasm module per machine kind (a feature each)                                                                                                                                                                   |
| `crates/user/wasm`                      | The light machines' devices as one wasm module: disks, network cards, CD/DVD drives, the screen and input, the cloud-init seed, on a PCI bus in a device tree                                                                      |
| `packages/engine`                       | The engine's JavaScript: its module on each thread, compiling and installing translated code, the threads that compile ahead                                                                                                       |
| `packages/display`                      | A machine's screen and input on the page: the screen drawn from its module's words, the keys as scan codes, the GPU worker                                                                                                         |
| `packages/net`                          | A machine's network thread: its cards on the page's networks (BroadcastChannel), the networks' services, the relay                                                                                                                 |
| `packages/runtime`                      | The machines' page: workers, storage (OPFS, export and import), clipboard, the connection to the relay                                                                                                                             |
| `packages/user`                         | The light machines' page: the Linux kernel for wasm on the guest's memory, a thread for each CPU, the engine's threads                                                                                                             |
| `packages/webui`                        | The app: the management screens and the machine's screen                                                                                                                                                                           |
| `packages/portal`                       | Opening servers running in a guest in the browser, from an origin apart from the app's (not built yet)                                                                                                                             |
| `third_party/<project>`                 | Other projects and our changes to them, and how each is built: EDK2 (the UEFI firmware), Mesa and virglrenderer (the renderers), LLVM (its wasm-ld) and Linux (the light machines' kernel)                                         |
| `tests`                                 | The engine's translations pinned (golden), interpreter and translation agreeing (native), the machines in a browser, the light machines                                                                                            |
| `tools`                                 | Development tools: `tm-run` (a machine of any kind on the terminal), a wasmtime host for translated code                                                                                                                           |
| `xtask`                                 | `cargo xtask`: building the modules, the firmware, the kernel, the external projects                                                                                                                                               |

## Rules

- What depends on what is one way, and Cargo keeps it: `crates/engine` depends on nothing of the project outside
  it; `crates/io` only on the engine's boundary (`api`, `memory`); `crates/system` and `crates/user` on `io` and the
  engine, never on each other. On the TypeScript side, `packages/engine`, `display` and `net` depend on no other
  package of the project; the app (`webui`) reaches a machine only through `runtime` and `user`.
- The engine and the parts both products use do not know which product runs them: a product's needs are a
  capability of the engine's boundary (an operating system outside the processors, say), not the product's name.
- What differs between instruction sets is in `crates/engine/cpu/<instruction set>`; what differs between machine
  kinds in `crates/system/platform/<machine kind>`. What a machine kind offers the app (its firmware, screens, CPU
  models) is data (`machine.json`), so the page has no code per instruction set.
- An instruction set is named as Rust, QEMU and the guest's `uname -m` name it (`x86_64`, `aarch64`, `riscv64`); a
  machine kind is `<instruction set>-<QEMU's name of the machine>` (`x86_64-q35`, `aarch64-virt`), in its crate's
  directory, its feature, its firmware's settings (`third_party/edk2/<kind>.toml`) and its output's
  (`packages/webui/public/<kind>/`).
