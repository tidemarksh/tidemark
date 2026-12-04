# SDK

`@tidemarksh/sdk` (`packages/sdk`) runs Tidemark machines from your own code, in a web page or in Node.js: PC
machines (`x86_64-q35`, `aarch64-virt`, `riscv64-virt`: an unmodified operating system with its firmware) and light
machines (`x86_64-light`, `aarch64-light`, `riscv64-light`: Linux programs on Tidemark's own Linux kernel). The same
`createMachine` in both; only where files are kept and how the machine reaches the internet differ.

```sh
npm install @tidemarksh/sdk
```

It is published from its first release on; until then, build the packages from the repository (`pnpm build` in
`packages/sdk`, after the modules are built). With it come `@tidemarksh/linux-x86_64`, `@tidemarksh/linux-aarch64` and
`@tidemarksh/linux-riscv64`, the light machines' kernels.

```ts
import { createMachine } from "@tidemarksh/sdk";

const vm = await createMachine({
  kind: "x86_64-light",
  disks: [
    { image: "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2", sizeGib: 16 },
  ],
  cloudInit: { user: "dev", password: "dev" },
});
await vm.start();
const r = await vm.exec("/bin/uname", ["-a"]);
```

## In a page

The page must be cross-origin isolated (`Cross-Origin-Opener-Policy: same-origin`,
`Cross-Origin-Embedder-Policy: require-corp`), because the machine's threads share memory.

The machines' modules, firmware and kernels are not bundled into your page: the SDK fetches the ones the machine needs
when it starts, from jsDelivr's copy of the packages of its own version (a light x86-64 machine: about 40 MB; a PC:
about 7.5 MB). Only the kind a machine is of is fetched. To serve them yourself, give `assets`: a URL where
`node_modules/@tidemarksh/sdk/modules/` is, with each `node_modules/@tidemarksh/linux-<isa>/vmlinux*.wasm` in its
`user/<isa>/` (served with CORS from another site).

With Vite, leave the SDK out of its pre-bundling, so that its workers stay beside it:
`optimizeDeps: { exclude: ["@tidemarksh/sdk"] }`.

Files are kept in the origin's private file system (OPFS), at places you name with `opfs(path)`. An image fetched from
a URL is kept there too and fetched once. With `net: { relay }`, an image from another site is fetched through the
relay, which needs no CORS; otherwise that site must allow CORS.

A page's machine has no internet unless you give a relay ([Running a relay](../hosting/relay.md)):
`net: { relay: "wss://relay.example.org/" }`.

## In Node.js

The same `createMachine`, for every kind. Its modules and kernels are read from node_modules (`assets`: a directory laid
out as above). Files are files: places are `file(path)`, and an image may also be given as a path. An image fetched from
a URL is kept in `~/.cache/tidemark`. The machine's threads are worker threads. Its internet goes straight through the
host's sockets (`net: { relay }` takes a relay instead, `net: null` none).

```ts
import { createMachine, file } from "@tidemarksh/sdk";

const vm = await createMachine({
  kind: "x86_64-q35",
  disks: [{ image: "debian-13-genericcloud-amd64.qcow2", sizeGib: 16, at: file("data/disk.qcow2") }],
  cloudInit: { user: "dev", password: "dev" },
});
```

## Keeping a machine

Nothing is kept for you beyond the places you name:

- A disk made from an image with `at` is kept there: made the first time (a disk over a qcow2 image, which is only read;
  a copy of a raw one), used as it is when it is there. A disk without `at` goes with the machine.
- `suspend()` saves the machine and stops it, and returns a snapshot: the devices' state (bytes, yours to keep) and
  where its memory was written (`saveAt`, by default a file of the machine's own). `createMachine({ ..., restore })`
  goes on from it, with the same disks as they were left.

```ts
const options = { kind: "x86_64-light", disks: [{ image, at: opfs("vm/disk.qcow2") }], saveAt: opfs("vm/memory") };
const vm = await createMachine(options);
await vm.start();
const snapshot = await vm.suspend();
vm.dispose();
// later
const again = await createMachine({ ...options, restore: snapshot });
await again.start(); // goes on from where it was suspended
```

A machine whose guest used its OpenGL (`screen: "virgl"`) is saved with what its renderer holds; one that used the
guest's Vulkan is not saved yet (`suspend` says so, and the machine goes on).

## Options

| Option                                |                                                                                                                            |
| ------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `kind`                                | a machine kind (`listKinds()` says which a site serves)                                                                    |
| `cpus`, `memoryMib`                   | 2 CPUs and 2048 MiB by default                                                                                             |
| `cpuModel`, `cpuFeatures`             | a CPU model the kind offers, and features added to it (PC kinds)                                                           |
| `firmware`                            | `uefi` (the default) or `bios` (x86-64)                                                                                    |
| `disks`                               | each `{ image, sizeGib, at, lazy }`; or a disk file at a place; or `{ file, over }`: a disk file and the images it is over |
| `cds`                                 | CD/DVD drives, each an image or `null` (PC kinds)                                                                          |
| `cloudInit`                           | `user`, `password` (or `passwordHash`), `sshKeys`; or your own `userData`, `metaData`, `networkConfig`, `vendorData`       |
| `screen`                              | `vga`, `virtio` or `virgl` (the guest's OpenGL); none: the terminal only                                                   |
| `kernelBoot`, `cmdline`               | a kernel booted directly (`kernel`, `initrd`, `cmdline`); a light machine's kernel command line                            |
| `fwCfg`, `smbiosStrings`, `bootOrder` | files the guest finds through fw_cfg, SMBIOS OEM strings, the firmware's boot order                                        |
| `net`                                 | `{ relay }`, `{ direct: true }` (Node.js) or `null`                                                                        |
| `nic`, `nics`                         | the network card's MAC and subnet (52:54:00:12:34:56 on 10.0.2.0/24); or several cards on networks of your own             |
| `uuid`, `hostname`                    | the machine's identity (its SMBIOS UUID and cloud-init's instance-id: keep it for a disk that goes on) and its host name   |
| `assets`                              | where the modules are served (above)                                                                                       |
| `saveAt`, `varsAt`, `restore`         | where `suspend` writes the memory; where the firmware keeps its variables; a snapshot to go on from                        |

An image (`ImageSource`) is a URL, a `Blob` or bytes, a place (`opfs()`, `file()`), or in Node.js a path. `lazy`: in a
page, a qcow2 image read from its URL as the guest reads it (HTTP ranges) instead of fetched whole first.

## The machine

|                                                                        |                                                                      |
| ---------------------------------------------------------------------- | -------------------------------------------------------------------- |
| `start()`, `shutdown()`, `stop()`, `reset()`, `ctrlAltDel()`           | `shutdown` presses the power button; `stop` pulls the plug           |
| `pause()`, `resume()`, `suspend()`                                     | `suspend` saves the machine and returns its snapshot (above)         |
| `attachTerminal(terminal)`, `resizeTerminal(cols, rows)`               | the console (xterm.js's Terminal, or anything with write and onData) |
| `attachScreen(canvas)`, `requestScreenSize(w, h)`, `screenshot()`      | the screen with keyboard and pointer (in a page)                     |
| `exec(path, args)`, `readFile(path)`, `writeFile(path, data)`          | through the guest agent (below)                                      |
| `port(n).fetch(path, init)`, `port(n).connect()`, `port(n).udp()`      | HTTP, a TCP connection, or UDP datagrams, to a port of the guest     |
| `on("state" \| "console" \| "log" \| "relay" \| "restored", listener)` | its events                                                           |
| `relay`, `dispose()`                                                   | the link to the relay; let go of everything                          |

`exec`, `readFile` and `writeFile` use qemu-guest-agent in the guest. When you give `cloudInit` fields (not your own
`userData`), the SDK adds the lines that install and start it. Commands fail after 3 s while it is not running yet.

`port(n)` reaches the guest from your code through the machine's own network, with no server in between and no relay
needed. `fetch` takes `init.signal` to give up on a server that does not answer. `udp()` exchanges datagrams with the
port, from a port of the machine's gateway: each `send` is one datagram (of at most 1472 bytes, what a frame of the
guest's network carries), each piece `onData` gives is one, and the exchange ends (`null`) after 2 minutes with none
either way.

## Opening a guest's web server in a tab

`openPortal(machine, port, { site })` gives an address that opens the guest's server in a tab of its own, on an
origin of its own: its pages, their requests and their WebSocket go to the guest through your page. `site` says where
your portal answers for a name: you serve the portal's site (the built `packages/portal`, for every name under one
domain, [Hosting the site](../hosting/site.md#the-portal)), which answers your pages only. Your site also serves a small
page that calls `portalBridge({ site })` (by default at `/portal-bridge.html`): the portal's tab reaches your page
through it. The portal lasts while your page and the machine do.

```ts
const site = (name: string) => `https://${name}-portal.example.org/`;
const portal = openPortal(vm, 8080, { site });
window.open(portal.url);
```

## Prepared machines

A page can resume a machine that was booted once and suspended where it was ready, instead of booting it:

```ts
import { createMachine, prepared } from "@tidemarksh/sdk";

const vm = await createMachine(await prepared("https://example.org/prepared/editor/"));
await vm.start(); // goes on where it was prepared
```

[`tidemark prepare`](../cli/prepare.md) makes them.

## Parts

Besides machines: `listKinds()` (the kinds a site serves, with what each offers), `diskTools()` (a new disk, a disk
over an image, a disk from an image, growing one, reading one out as a raw image, a password's hash, on files at
places), `testRelay()`, `checkUrl()`, `checkUrlThroughRelay()` and `fetchThroughRelay()`.
