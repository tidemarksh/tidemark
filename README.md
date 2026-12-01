<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-wordmark-dark.svg">
    <img alt="tidemark" src="assets/logo-wordmark.svg" width="420">
  </picture>
</h1>

Run unmodified x86-64, Arm64 and RISC-V operating systems in your browser. Nothing to install.

- **Machines**: a PC (q35) or an Arm board (`virt`) with UEFI. Install from an ISO, or start from a cloud image or a
  disk image.
- **Light machines**: Linux programs on a Linux kernel compiled to WebAssembly. No PC is emulated.

Guest code is translated to WebAssembly. Only the relay for network traffic runs outside the browser. RISC-V is
planned.

## Features

- Up to 64 processors, and more than 4 GiB of memory
- x86-64-v2 or Armv8.0-A processors
- Screen, keyboard and mouse; 3D with OpenGL (VirGL on WebGL2) and Vulkan (Venus on WebGPU)
- qcow2 disks stored in the browser, CD/DVD drives
- Networks between machines; internet access through a relay
- Suspend and Pause

## Running it

```
nix develop
pnpm install
cargo xtask wasm                                        # machines, engine, GPU renderers
nix develop .#firmware --command cargo xtask firmware   # UEFI firmware
cargo xtask linux && cargo xtask wasm user              # light machines: kernel and devices
cargo run --release -p tm-relay                         # relay on 127.0.0.1:8765
pnpm dev                                                # app on http://localhost:5173/
```

Tested in Chrome and Edge. Firefox is not tested yet.

## Documentation

- [Using the app](docs/vm/README.md)
- [Running a relay](docs/hosting/relay.md)
- [Architecture](docs/architecture/README.md)
- [Contributing](CONTRIBUTING.md)

## License

Licensed under either of the Apache License, Version 2.0 (`LICENSE-APACHE`) or the MIT license (`LICENSE-MIT`), at
your option. Code under `third_party/` keeps its own license.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as defined
in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
