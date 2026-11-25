# tidemark

A virtual machine that runs unmodified x86-64 operating systems and software entirely inside a web browser.

Only the scaffold exists so far (the directory layout and the tool settings); there is no working code yet.

## Layout

The top level is split by language: Rust in `crates/`, TypeScript in `packages/`.

| Path                           | Contents                                                                                                                                                                                                                                                              |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/engine-api`            | The boundary between the engine (which runs guest code) and everything else                                                                                                                                                                                           |
| `crates/engine`                | The engines, whatever the instruction set: the translating engine's dispatcher, the search for a function's code, the assembly of a unit's wasm function, the runtime's common part, the interpreting engine; what an instruction set plugs in (`isa.rs`)             |
| `crates/isa/x86_64`            | x86-64 as the guest sees it: state, instruction semantics, exceptions, page tables, CPU models and CPUID; what it plugs into the engines (`engine/`)                                                                                                                  |
| `crates/isa/aarch64`           | AArch64 (Armv8.0-A) as the guest sees it, and what it plugs into the engines (`engine/`)                                                                                                                                                                              |
| `crates/memory`                | Guest physical memory, the port for devices and DMA, ordering, self-modifying code detection                                                                                                                                                                          |
| `crates/machine`               | What every machine kind provides to whoever runs it (the scheduler, the files thread, the entry points), its configuration and build, what it offers (`machine.json`), the saved state's form, SMBIOS, the device tree writer                                         |
| `crates/platform/x86_64-q35`   | The x86-64 PC (QEMU's q35): APIC, PIC, PIT, HPET, ACPI, RTC, PS/2, BIOS, boot                                                                                                                                                                                         |
| `crates/platform/aarch64-virt` | QEMU's AArch64 virt machine: GICv3, generic timer, PL011, PL031, PL061, PCI Express with virtio, fw_cfg, flash                                                                                                                                                        |
| `crates/devices`               | Devices that do not depend on the machine kind: disks and image formats, CD-ROM, network, display, input, serial (16550, PL011), clocks (MC146818, PL031), GPIO (PL061)                                                                                               |
| `crates/vmm`                   | Running a machine of any kind: one scheduler (a thread per processor, time, pause and resume, Suspend), the thread that holds the files                                                                                                                               |
| `crates/netstack`              | Termination of the guest's network, the virtual switch                                                                                                                                                                                                                |
| `crates/relay-proto`           | The protocol spoken with the relay                                                                                                                                                                                                                                    |
| `crates/relay`                 | The relay server (runs outside the browser)                                                                                                                                                                                                                           |
| `crates/wasm`                  | The browser build: one module per machine kind (a feature each), the same entry points                                                                                                                                                                                |
| `crates/gpu`                   | What runs in the machine tab's GPU worker: the device's and the renderers' agreement (`link`), the guest OpenGL renderer (`virgl`: virglrenderer driven from the ring, and made to run on WebGL2), the C APIs it calls (`*-sys`, generated by `cargo xtask bindings`) |
| `packages/runtime`             | Workers, storage (OPFS, export and import), display and input, clipboard, connection to the relay                                                                                                                                                                     |
| `packages/portal`              | Opens servers running in the guest in the browser (served from an origin separate from the app)                                                                                                                                                                       |
| `packages/webui`               | The management screens and the machine screen, offline support, and the service worker that adds the isolation headers where the server cannot                                                                                                                        |
| `firmware/<machine kind>`      | How each machine kind's UEFI firmware is built (`firmware.toml`)                                                                                                                                                                                                      |
| `guest/linux/x86_64`           | Helpers installed inside the guest                                                                                                                                                                                                                                    |
| `third_party/<project>`        | External projects built into static libraries for the browser side: how to build each (`build.toml`) and the headers it needs there (`include/`): virglrenderer. No code of ours runs from here                                                                       |
| `tools`                        | Development tools (not part of the product): native runners of the machines, a wasmtime host for translated code                                                                                                                                                      |
| `tests`                        | Tests                                                                                                                                                                                                                                                                 |
| `docs`                         | Public documentation, including how to host the app yourself                                                                                                                                                                                                          |
| `xtask`                        | The entry point: `cargo xtask`, including assembling the static files to deploy (built into `target/`, never committed)                                                                                                                                               |
| `flake.nix`                    | Every tool the project is built and checked with, pinned (`flake.lock`): `nix develop`                                                                                                                                                                                |

Names: an instruction set is named as Rust, QEMU and the guest's `uname -m` name it (`x86_64`, `aarch64`,
`riscv64`); a machine kind is `<instruction set>-<QEMU's name of the machine>` (`x86_64-q35`, `aarch64-virt`), in
its crate's directory, its feature, its firmware's directory and its output's (`packages/webui/public/<kind>/`).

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

Every tool is pinned in `flake.nix` and `flake.lock`: `nix develop` gives a shell with all of them, and
`nix develop .#firmware` one with what builds the firmware. The tasks use the tools on PATH and never call Nix, so the
same versions installed another way work too: Rust as `rust-toolchain.toml` names it, Node.js 26, pnpm as
`package.json` names it (`packageManager`), Python 3 with PyYAML, Emscripten as `third_party/virglrenderer/build.toml`
names it, git; for the tests Chromium (`TM_CHROMIUM` names another), qemu-img, qemu-aarch64 and clang; for the firmware
EDK2's tools as `firmware/<kind>/firmware.toml` lists them.

```
nix develop
pnpm install
cargo xtask wasm         # each machine kind's wasm module (with machine.json) and the GPU renderers', into packages/webui/public/
nix develop .#firmware --command cargo xtask firmware   # the UEFI firmware, into packages/webui/public/<kind>/firmware/
cargo xtask third-party  # the external projects (virglrenderer, with Emscripten), into static libraries in target/
pnpm dev               # the web UI's development server (Vite+)
pnpm build             # the web UI's static files, into target/webui
pnpm check             # formatting, lint and type checks (vp check)
pnpm test              # tests (vp test)
cargo test --workspace
QEMU_IMG=/path/to/qemu-img cargo test -p tm-devices   # also checks the qcow2 images against QEMU's tools
```

The firmware is the EDK2 commit named in its `firmware.toml`, built unmodified, with its license notices next to it (`NOTICE.txt`, `LICENSES/`). `tools/run` runs
a machine of any kind on the terminal, interpreted or translated (wasmtime), for development and the native tests. The TypeScript
side uses Vite+ (`vp`) for building, checking and testing, and Solid 2.0 for the web UI.

## License

Apache-2.0 (`LICENSE`).
