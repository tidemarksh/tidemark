# tidemark

A virtual machine that runs unmodified x86-64 operating systems and software entirely inside a web browser.

Only the scaffold exists so far (the directory layout and the tool settings); there is no working code yet.

## Layout

The top level is split by language: Rust in `crates/`, TypeScript in `packages/`.

| Path                                | Contents                                                                                                                                                                  |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/engine-api`                 | The boundary between the engine (which runs guest code) and everything else                                                                                               |
| `crates/engine`                     | The part of the engine that does not depend on the instruction set: where translated code lives and runs, a vCPU's block, the TLB tables, the structuring of control flow |
| `crates/isa/x86_64`                 | x86-64 as the guest sees it: state, instruction semantics, exceptions, page tables, CPU models and CPUID; its translating engine                                          |
| `crates/isa/arm64`                  | arm64 (Armv8.0-A) as the guest sees it, and its engines (interpreting, translating)                                                                                       |
| `crates/memory`                     | Guest physical memory, the port for devices and DMA, ordering, self-modifying code detection                                                                              |
| `crates/machine`                    | Contracts for device placement and interrupt wiring, building a machine from its configuration, boot, clock, reset and power                                              |
| `crates/platform/pc`                | The x86-64 PC: APIC, PIC, PIT, HPET, ACPI, RTC, PS/2, BIOS, boot                                                                                                          |
| `crates/platform/arm64-virt`        | QEMU's arm64 virt machine: GICv3, generic timer, PL011, PL031, PL061, PCI Express with virtio, fw_cfg, flash                                                              |
| `crates/devices`                    | Devices that do not depend on the instruction set: disks and image formats, CD-ROM, network, display, input, serial                                                       |
| `crates/vmm`                        | Running the machine: how vCPUs run, time, pause and resume, saving and restoring state                                                                                    |
| `crates/netstack`                   | Termination of the guest's network, the virtual switch                                                                                                                    |
| `crates/relay-proto`                | The protocol spoken with the relay                                                                                                                                        |
| `crates/relay`                      | The relay server (runs outside the browser)                                                                                                                               |
| `crates/wasm`                       | The browser build (the crates above as one wasm module)                                                                                                                   |
| `packages/runtime`                  | Workers, storage (OPFS, export and import), display and input, clipboard, connection to the relay                                                                         |
| `packages/portal`                   | Opens servers running in the guest in the browser (served from an origin separate from the app)                                                                           |
| `packages/webui`                    | The management screens and the machine screen, offline support, and the service worker that adds the isolation headers where the server cannot                            |
| `firmware/x86_64`, `firmware/arm64` | How the UEFI firmware (OVMF, ArmVirtQemu) is built, and its license notices                                                                                               |
| `guest/linux/x86_64`                | Helpers installed inside the guest                                                                                                                                        |
| `tools`                             | Development tools (not part of the product): native runners of the machines, a wasmtime host for translated code                                                          |
| `tests`                             | Tests                                                                                                                                                                     |
| `docs`                              | Public documentation, including how to host the app yourself                                                                                                              |
| `xtask`                             | The entry point: `cargo xtask`, including assembling the static files to deploy (built into `target/`, never committed)                                                   |

## Usage

A machine runs for real when it starts through UEFI (EDK2's OVMF, which boots from its first disk) or boots a Linux
kernel directly (its kernel and initial RAM disk chosen among the boot files imported on the Storage page, under
Advanced): the VM's wasm module runs in workers on shared memory, with the serial port as its console. Each machine
keeps its own UEFI variables. A machine can be made from a cloud image (Debian's, Ubuntu's): the image becomes its
disk, grown to the chosen size, with a cloud-init seed: its user-data, meta-data, network-config and vendor-data can
each be written as the user likes and go as written; the user-data and meta-data not written are made from the user
given in Create VM (a password, kept only as a hash, and SSH keys), as Proxmox VE does. A machine can also be given
fw_cfg items and SMBIOS OEM strings, as QEMU's `-fw_cfg` and `-smbios type=11` give them: Ignition (Fedora CoreOS,
Flatcar) and systemd's credentials read them. Machines on the same virtual network reach each other, in any tab of this browser:
one tab serves the network (DHCP, DNS for the machines' names under `tidemark.internal`, a gateway that answers
ping); the internet is not reachable until the relay exists. Disks are kept in the browser's storage (OPFS) in the qcow2 format, taking room only for
what was written; raw and qcow2 images are imported and exported on the Storage page. Booting through BIOS and from
an ISO are not implemented yet; a BIOS machine runs on a stand-in (`FakeMachine` in `packages/runtime`) that pretends
to boot.

```
pnpm install
cargo xtask wasm       # the VM's wasm module, into packages/webui/public/tidemark.wasm
cargo xtask firmware   # the UEFI firmware (needs nix and git), into packages/webui/public/firmware
pnpm dev               # the web UI's development server (Vite+)
pnpm build             # the web UI's static files, into target/webui
pnpm check             # formatting, lint and type checks (vp check)
pnpm test              # tests (vp test)
cargo test --workspace
QEMU_IMG=/path/to/qemu-img cargo test -p tm-devices   # also checks the qcow2 images against QEMU's tools
```

The Rust toolchain is pinned in `rust-toolchain.toml`, pnpm in `package.json` (`packageManager`), and the tools that
build the firmware in `firmware/x86_64/flake.lock`; the firmware is the EDK2 commit named in `xtask`, built unmodified,
with its license notices next to it (`NOTICE.txt`, `LICENSES/`). `tools/run` runs a machine on the terminal with the
processors interpreted (slow, for checking the machine and the firmware without the engine). The TypeScript
side uses Vite+ (`vp`) for building, checking and testing, and Solid 2.0 for the web UI.

## License

Apache-2.0 (`LICENSE`).
