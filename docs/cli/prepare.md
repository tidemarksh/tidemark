# `tidemark prepare`

```sh
tidemark prepare --image FILE|URL (--http-port PORT | --ready COMMAND) --out DIR [--arch x86_64|aarch64|riscv64]
                 [--cpus N] [--mem MIB] [--disk GIB]
```

Boots the image on a light machine until an HTTP server answers on `PORT`, or until `COMMAND` succeeds in the guest
(through its guest agent, which the image must then have), suspends it there, and writes it to `DIR`. A page then
resumes it instead of booting ([SDK](../sdk/README.md)):

```ts
const vm = await createMachine(await prepared("https://example.org/prepared/editor/"));
await vm.start(); // goes on where it was prepared
```

`DIR` holds `machine.json`, the disk (`disk.qcow2`, compressed with `qemu-img`, which must be on `PATH`), the memory
(`memory.zst`: only the parts that are not zeros, compressed with zstd with a long window, which the SDK decodes
itself) and the devices' state. Compressing the memory takes a few minutes.

- The saved state belongs to the kernels and device modules it was made with. `machine.json` records their digest, and
  the page refuses a prepared machine made with other ones. Prepare it again whenever you update Tidemark.
- The guest keeps the network card's address and its IP address. The page puts each prepared machine on a network of
  its own with the same subnet.
- The image must start its server itself (a systemd service, for example): nothing is run in the guest but `COMMAND`.

The demos' machine (`apps/play`) is prepared this way: Debian with Code OSS's server, the tutorial's folder, Docker and
nginx's image (`cargo xtask code-oss`, then `pnpm image` and `pnpm prepare-demo`).
