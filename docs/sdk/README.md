# SDK

`@tidemarksh/sdk` (`packages/sdk`) runs Tidemark machines from your own code: in a web page, any machine kind; in
Node.js, light machines. It is not on npm yet.

## In a page

The page must be cross-origin isolated (`Cross-Origin-Opener-Policy: same-origin`,
`Cross-Origin-Embedder-Policy: require-corp`), because the machine's threads share memory. `assets` is where the VM
app's built files are served (the kinds' modules, firmware and kernels).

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
  assets: "https://tidemark.example.org/",
});
vm.attachTerminal(terminal); // xterm.js's Terminal, or anything with write, onData, cols and rows
await vm.start();
```

The machine is kept in the browser's storage (OPFS). Calling `createMachine` again with the same `name` gives you that
machine back, with its disks as they were. An image fetched before from the same URL is reused.

| Option                          |                                                                                                               |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `kind`                          | `x86_64-q35`, `aarch64-virt`, `x86_64-light`, `aarch64-light`                                                 |
| `cpus`, `memoryMib`, `cpuModel` | 2 CPUs and 2048 MiB by default                                                                                |
| `disks`                         | each `{ image, sizeGib }`: the image from a URL, a `Blob` or bytes, or `{ saved: id }` for one already stored |
| `cds`                           | ISO images (not on light machines)                                                                            |
| `cloudInit`                     | `user`, `password`, `sshKeys`, or your own `userData`, `metaData`, `networkConfig`                            |
| `screen`                        | `vga`, `virtio` or `virgl`; none: the terminal only                                                           |
| `relay`                         | the relay's WebSocket URL ([Running a relay](../hosting/relay.md)); none: no internet                         |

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

The same `createMachine`, for light machines. Disks are files: `keepAt` keeps a disk at a path (it is made from the
image the first time), and `keepStateAt` is a directory for `suspend()`. The internet goes through a relay inside the
process unless you give `relay`.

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
const vm = await createMachine({ name: "editor", prepared: "https://example.org/prepared/editor/", relay, assets });
await vm.start(); // resumes where it was prepared
```

[`tidemark prepare`](../cli/prepare.md) makes them.
