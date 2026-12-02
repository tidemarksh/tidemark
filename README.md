<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-wordmark-dark.svg">
    <img alt="tidemark" src="assets/logo-wordmark.svg" width="420">
  </picture>
</h1>

Run unmodified x86-64, Arm64 and RISC-V operating systems in your browser. Nothing to install.

- **Machines**: a PC (q35), an Arm board or a RISC-V board (`virt`), with UEFI. Install from an ISO, or start from a
  cloud image or a disk image.
- **Light machines**: Linux programs on a Linux kernel compiled to WebAssembly, in a page or in Node.js. No PC is
  emulated; Docker runs in them.

Guest code is translated to WebAssembly. Only the relay for network traffic runs outside the browser.

Try [the demos](https://play.tidemark.sh/) (Docker in a tab, an editor in a tab) or [the app](https://vm.tidemark.sh/).

## Features

- Up to 64 processors, and more than 4 GiB of memory
- x86-64-v2, Armv8.0-A or RVA23 processors
- Screen, keyboard and mouse; 3D with OpenGL (VirGL on WebGL2) and Vulkan (Venus on WebGPU)
- qcow2 disks stored in the browser, CD/DVD drives
- Networks between machines; internet access through a relay
- Suspend and Pause: a machine is saved with its memory and devices (the guest's OpenGL included) and goes on later
- A guest's web server opened in a tab of its own (the portal)
- The SDK: machines in your own page or in Node.js, and the `tidemark` command

## Running it

```
nix develop
pnpm install
cargo xtask wasm                                        # machines, engine, GPU renderers
nix develop .#firmware --command cargo xtask firmware   # UEFI firmware
cargo xtask linux && cargo xtask wasm user              # light machines: kernels and devices
cargo run --release -p tm-relay                         # relay on 127.0.0.1:8765
pnpm dev                                                # app on http://localhost:5173/
```

Tested in Chrome and Edge. Firefox is not tested yet.

## Documentation

- [Using the app](docs/vm/README.md)
- [The SDK](docs/sdk/README.md) and [the `tidemark` command](docs/cli/README.md)
- [Running a relay](docs/hosting/relay.md) and [hosting the site](docs/hosting/site.md)
- [Performance](docs/performance.md), next to QEMU with KVM and with TCG
- [Architecture](docs/architecture/README.md)
- [Contributing](CONTRIBUTING.md)

## License

Licensed under either of the Apache License, Version 2.0 (`LICENSE-APACHE`) or the MIT license (`LICENSE-MIT`), at
your option. Code under `third_party/` keeps its own license.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work, as defined
in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
