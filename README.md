<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-wordmark-dark.svg">
    <img alt="tidemark" src="assets/logo-wordmark.svg" width="420">
  </picture>
</h1>

Virtual machines that run unmodified x86-64 and AArch64 software entirely inside a web browser. Nothing runs on a
server but the relay that carries the guests' network traffic; there are no native helpers and no browser flags.

An engine (a library) translates the guest's code to WebAssembly as it runs. Two products are built on it:

- **Machines** that run a whole operating system, as a PC (QEMU's q35, x86-64) or an Arm board (QEMU's `virt`,
  AArch64), started through UEFI: installed from an ISO, made from a cloud image, or booted from a disk image.
- **Light machines** that run Linux programs (x86-64, 32-bit x86, AArch64) on a Linux kernel built for WebAssembly,
  with no PC emulated under them: a distribution's own programs, from a cloud image or a disk image.

## What a machine has

- Up to 64 processors (the tests run 16), and more than 4 GiB of memory (64-bit WebAssembly memory).
- An x86-64-v2 CPU (SSE3 to SSE4.2) or an Armv8.0-A one.
- A screen and keyboard and mouse: a VGA or virtio GPU; 3D through VirGL (the guest's OpenGL, drawn with WebGL2) and
  Venus (the guest's Vulkan, drawn with WebGPU).
- Disks kept in the browser's storage (OPFS) as qcow2 images, imported and exported as qcow2 or raw; CD/DVD drives.
- Networks between the machines of the browser, and the internet through a relay (TCP and UDP).
- Suspend (its state saved, to go on later) and Pause.

## Running it

The tools are pinned in `flake.nix`; `nix develop` gives a shell with them.

```
nix develop
pnpm install
cargo xtask wasm                                        # the machines', the engine's and the GPU renderers' modules
nix develop .#firmware --command cargo xtask firmware   # the UEFI firmware
cargo xtask linux && cargo xtask wasm user              # the light machines' Linux kernel and devices module
cargo run --release -p tm-relay                         # the relay, on 127.0.0.1:8765
pnpm dev                                                # the app, on http://localhost:5173/
```

Chromium-based browsers (Chrome, Edge) run it; Firefox is not tested yet.

## Documentation

- [Using the app](docs/vm/README.md): making machines, installing from an ISO, cloud images, disks, networks, the
  screen and 3D, suspending.
- [Running a relay](docs/hosting/relay.md).
- [How it is built](docs/architecture/README.md): the engine, the CPUs, the machines, the devices, the light
  machines, the page.
- [Contributing](CONTRIBUTING.md).

## License

Licensed under either of the Apache License, Version 2.0 (`LICENSE-APACHE`) or the MIT license (`LICENSE-MIT`), at
your option. What is under `third_party/` is under its own project's license.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as defined
in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
