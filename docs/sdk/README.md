# SDK

`@tidemarksh/sdk` (`packages/sdk`) runs Tidemark machines from your own code: in a web page, any machine kind; in
Node.js, light machines.

```sh
npm install @tidemarksh/sdk
```

It is published from its first release on; until then, build the packages from the repository (`pnpm build` in
`packages/sdk`, after the modules are built). With it come `@tidemarksh/linux-x86_64` and `@tidemarksh/linux-aarch64`,
the light machines' kernels.

## In a page

The page must be cross-origin isolated (`Cross-Origin-Opener-Policy: same-origin`,
`Cross-Origin-Embedder-Policy: require-corp`), because the machine's threads share memory.

The machines' modules, firmware and kernels are not bundled into your page: the SDK fetches the ones the machine needs
when it starts, from jsDelivr's copy of the packages of its own version (a light x86 machine: about 40 MB; a PC: about
7.5 MB). To serve them yourself, give `assets`: a URL where `node_modules/@tidemarksh/sdk/modules/` is, with each
`node_modules/@tidemarksh/linux-<isa>/vmlinux*.wasm` in its `user/<isa>/` (served with CORS from another site).

With Vite, leave the SDK out of its pre-bundling, so that its workers stay beside it:
`optimizeDeps: { exclude: ["@tidemarksh/sdk"] }`.

```ts
import { createMachine } from "@tidemarksh/sdk";

const vm = await createMachine({
  name: "demo",
  kind: "x86_64-light",
  disks: [
    { image: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2", sizeGib: 16 },
  ],
  cloudInit: { user: "dev", password: "dev" },
  relay: "wss://relay.example.org/",
});
vm.attachTerminal(terminal); // xterm.js's Terminal, or anything with write, onData, cols and rows
await vm.start();
```

The machine is kept in the browser's storage (OPFS). Calling `createMachine` again with the same `name` gives you that
machine back, with its disks as they were. An image fetched before from the same URL is reused.

| Option                          |                                                                                                               |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `kind`                          | `x86_64-q35`, `aarch64-virt`, `riscv64-virt`, `x86_64-light`, `aarch64-light`, `riscv64-light`                |
| `cpus`, `memoryMib`, `cpuModel` | 2 CPUs and 2048 MiB by default                                                                                |
| `disks`                         | each `{ image, sizeGib }`: the image from a URL, a `Blob` or bytes, or `{ saved: id }` for one already stored |
| `cds`                           | ISO images (not on light machines)                                                                            |
| `cloudInit`                     | `user`, `password`, `sshKeys`, or your own `userData`, `metaData`, `networkConfig`                            |
| `screen`                        | `vga`, `virtio` or `virgl`; none: the terminal only                                                           |
| `relay`                         | the relay's WebSocket URL ([Running a relay](../hosting/relay.md)); none: no internet                         |
| `assets`                        | where the modules are served yourself (above); none: jsDelivr                                                 |

With a relay, an image from another site is fetched through it, which needs no CORS; without one, that site must
allow CORS. An image from the page's own site is fetched directly.

## The machine

|                                                               |                                                            |
| ------------------------------------------------------------- | ---------------------------------------------------------- |
| `start()`, `shutdown()`, `stop()`                             | `shutdown` presses the power button; `stop` pulls the plug |
| `pause()`, `resume()`, `suspend()`                            | `suspend` saves the machine; the next `start` resumes it   |
| `attachTerminal(terminal)`, `attachScreen(canvas)`            | the console; the screen with keyboard and mouse            |
| `exec(path, args)`, `readFile(path)`, `writeFile(path, data)` | through the guest agent (below)                            |
| `port(n).fetch(path, init)`, `port(n).connect()`              | HTTP, or a TCP connection, to a port of the guest          |
| `on("state" \| "console" \| "log", listener)`                 |                                                            |
| `dispose()`                                                   |                                                            |

`exec`, `readFile` and `writeFile` use qemu-guest-agent in the guest. When you give `cloudInit` fields (not your own
`userData`), the SDK adds the lines that install and start it. Commands fail after 3 s while it is not running yet.

`port(n)` reaches the guest from the page through the machine's network, with no server in between. The guest needs a
network card, so give `relay`.

## In Node.js

The same `createMachine`, for light machines. Its modules and kernels are read from node_modules (`assets`: a
directory laid out as above). Disks are files: `keepAt` keeps a disk at a path (it is made from the image the first
time), and `keepStateAt` is a directory for `suspend()`. The internet goes through a relay inside the process unless
you give `relay`.

```ts
import { createMachine } from "@tidemarksh/sdk";

const vm = await createMachine({
  kind: "x86_64-light",
  disks: [{ image: "debian-13-genericcloud-amd64.qcow2", sizeGib: 16, keepAt: "data/disk.qcow2" }],
  cloudInit: { user: "dev", password: "dev" },
});
await vm.start();
const r = await vm.exec("/bin/uname", ["-a"]);
```

## Prepared machines

A page can resume a machine that was booted once and suspended where it was ready, instead of booting it:

```ts
const vm = await createMachine({ name: "editor", prepared: "https://example.org/prepared/editor/", relay });
await vm.start(); // resumes where it was prepared
```

[`tidemark prepare`](../cli/prepare.md) makes them.
