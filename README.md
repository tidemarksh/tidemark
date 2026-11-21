# tidemark

A virtual machine that runs unmodified x86-64 operating systems and software entirely inside a web browser.

Only the scaffold exists so far (the directory layout and the tool settings); there is no working code yet.

## Layout

The top level is split by language: Rust in `crates/`, TypeScript in `packages/`.

| Path                                                     | Contents                                                                                                                                       |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/engine-api`                                      | The boundary between the engine (which runs guest code) and everything else                                                                    |
| `crates/engine`                                          | The part of the engine that does not depend on the instruction set                                                                             |
| `crates/isa/x86_64`                                      | x86-64 as the guest sees it: state, instruction semantics, exceptions, page tables, CPU models and CPUID                                       |
| `crates/isa/aarch64`, `crates/isa/riscv64`               | Instruction sets to be added later                                                                                                             |
| `crates/memory`                                          | Guest physical memory, the port for devices and DMA, ordering, self-modifying code detection                                                   |
| `crates/machine`                                         | Contracts for device placement and interrupt wiring, building a machine from its configuration, boot, clock, reset and power                   |
| `crates/platform/pc`                                     | The x86-64 PC: APIC, PIC, PIT, HPET, ACPI, RTC, PS/2, BIOS, boot                                                                               |
| `crates/platform/arm-virt`, `crates/platform/riscv-virt` | Machine types to be added later                                                                                                                |
| `crates/devices`                                         | Devices that do not depend on the instruction set: disks and image formats, CD-ROM, network, display, input, serial                            |
| `crates/vmm`                                             | Running the machine: how vCPUs run, time, pause and resume, saving and restoring state                                                         |
| `crates/netstack`                                        | Termination of the guest's network, the virtual switch                                                                                         |
| `crates/relay-proto`                                     | The protocol spoken with the relay                                                                                                             |
| `crates/relay`                                           | The relay server (runs outside the browser)                                                                                                    |
| `crates/wasm`                                            | The browser build (the crates above as one wasm module)                                                                                        |
| `packages/runtime`                                       | Workers, storage (OPFS, export and import), display and input, clipboard, connection to the relay                                              |
| `packages/portal`                                        | Opens servers running in the guest in the browser (served from an origin separate from the app)                                                |
| `packages/webui`                                         | The management screens and the machine screen, offline support, and the service worker that adds the isolation headers where the server cannot |
| `firmware/x86_64`                                        | How the UEFI firmware is built, and its license notices                                                                                        |
| `guest/linux/x86_64`                                     | Helpers installed inside the guest                                                                                                             |
| `tools`                                                  | Development tools (not part of the product)                                                                                                    |
| `tests`                                                  | Tests                                                                                                                                          |
| `docs`                                                   | Public documentation, including how to host the app yourself                                                                                   |
| `xtask`                                                  | The entry point: `cargo xtask`, including assembling the static files to deploy (built into `target/`, never committed)                        |

## Usage

The web UI runs on a stand-in machine (`FakeMachine` in `packages/runtime`) until the real one exists: it pretends to
boot, echoes the console and draws a test picture. Machines, ISOs and disks are kept in the browser's storage (OPFS).

```
pnpm install
pnpm dev            # the web UI's development server (Vite+)
pnpm build          # the web UI's static files, into target/webui
pnpm check          # formatting, lint and type checks (vp check)
pnpm test           # tests (vp test)
cargo xtask
```

The Rust toolchain is pinned in `rust-toolchain.toml`, and pnpm in `package.json` (`packageManager`). The TypeScript
side uses Vite+ (`vp`) for building, checking and testing, and Solid 2.0 for the web UI.

## License

Apache-2.0 (`LICENSE`).
