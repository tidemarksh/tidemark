// A light machine of KIND from IMAGE: a counter in the guest, suspend() to a snapshot, a new machine restored from it on
// the same disk (kept at a place): the counter goes on, and the disk takes writes.
import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

import { agent, result, say, sdk, sh } from "./lib.mjs";

const [kind, image] = process.argv.slice(2);
const dir = join(tmpdir(), `tm-sdk-snapshot-${process.pid}`);
mkdirSync(dir, { recursive: true });
const options = {
  kind,
  cpus: 2,
  memoryMib: 2048,
  disks: [{ image, sizeGib: 8, at: sdk.file(join(dir, "disk.qcow2")) }],
  cloudInit: { user: "dev", password: "dev" },
  saveAt: sdk.file(join(dir, "memory")),
};
let vm = await sdk.createMachine(options);
await vm.start();
await agent(vm, 900_000);
await sh(vm, "nohup sh -c 'n=0; while true; do n=$((n+1)); echo $n > /tmp/count; sleep 1; done' >/dev/null 2>&1 &");
await new Promise((r) => setTimeout(r, 4000));
const before = Number((await sh(vm, "cat /tmp/count")).out);
const snapshot = await vm.suspend();
say(`suspended at ${before}; its state ${snapshot.state.length} bytes`);
vm.dispose();
vm = await sdk.createMachine({ ...options, restore: snapshot });
await vm.start();
await agent(vm, 60_000);
const after = Number((await sh(vm, "cat /tmp/count")).out);
await new Promise((r) => setTimeout(r, 3000));
const later = Number((await sh(vm, "cat /tmp/count")).out);
const written = (await sh(vm, "echo kept > /var/tmp/written && sync && cat /var/tmp/written")).out;
vm.stop();
vm.dispose();
rmSync(dir, { recursive: true, force: true });
result({ before, after, later, written });
