# `tidemark prepare`

```sh
tidemark prepare --image FILE|URL --http-port PORT --out DIR [--arch A] [--cpus N] [--mem MIB] [--disk GIB]
```

Boots the image on a light machine until an HTTP server answers on `PORT`, suspends it there, and writes it to `DIR`.
A page then resumes it instead of booting ([SDK](../sdk/README.md)):

```ts
const vm = await createMachine({ name: "editor", prepared: "https://example.org/prepared/editor/", relay, assets });
await vm.start(); // resumes where it was prepared
```

`DIR` holds `machine.json`, the disk (`disk.qcow2`, compressed with `qemu-img`, which must be on `PATH`), the memory
(`memory.gz`: only the parts that are not zeros) and the devices' state.

- The saved state belongs to the kernels and device modules it was made with. `machine.json` records their digest, and
  the page refuses a prepared machine made with other ones. Prepare it again whenever you update Tidemark.
- The guest keeps the network card's address and its IP address. The page puts each prepared machine on a network of
  its own with the same subnet.
- The image must start its server itself (a systemd service, for example): nothing is run in the guest.

The editor demo (`apps/play`) prepares Debian with Code OSS's server this way: `cargo xtask code-oss`, then
`pnpm image` and `pnpm prepare-code` in `apps/play`.
