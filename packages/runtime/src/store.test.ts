import { describe, expect, it } from "vite-plus/test";

import { newVmConfig } from "./config.ts";
import { memoryDirectory } from "./directory.ts";
import { StoreError, VmStore } from "./store.ts";

async function freshStore() {
  return VmStore.open(memoryDirectory());
}

describe("VmStore", () => {
  it("creates, lists, updates and deletes machines", async () => {
    const store = await freshStore();
    const disk = await store.createDisk("debian disk", 8 * 2 ** 30);
    await store.createVm({ ...newVmConfig("vm-1", "debian"), disks: [disk.id] });

    const [vm] = await store.listVms();
    expect(vm.config.name).toBe("debian");
    expect(vm.diskCapacityBytes).toBe(8 * 2 ** 30);
    expect(vm.diskUsedBytes).toBe(0);
    expect(vm.record.lastStartedAt).toBeNull();

    await store.updateVm({ ...vm.config, memoryMib: 4096 });
    await store.markStarted("vm-1");
    const updated = await store.getVm("vm-1");
    expect(updated?.config.memoryMib).toBe(4096);
    expect(updated?.record.lastStartedAt).not.toBeNull();

    await store.deleteVm("vm-1");
    expect(await store.listVms()).toEqual([]);
    // The machine's disk went with it.
    expect(await store.listImages()).toEqual([]);
  });

  it("refuses a second machine with the same name", async () => {
    const store = await freshStore();
    await store.createVm(newVmConfig("vm-1", "debian"));
    await expect(store.createVm(newVmConfig("vm-2", "Debian"))).rejects.toBeInstanceOf(StoreError);
  });

  it("imports an ISO, reports its use, and refuses to delete it while attached", async () => {
    const store = await freshStore();
    const progress: number[] = [];
    const iso = await store.importImage("iso", { file: new File([new Uint8Array(4096)], "installer.iso") }, (bytes) =>
      progress.push(bytes),
    );
    expect(iso).toMatchObject({ kind: "iso", name: "installer.iso", sizeBytes: 4096 });
    expect(progress.at(-1)).toBe(4096);

    await store.createVm({ ...newVmConfig("vm-1", "debian"), cdroms: [iso.id] });
    const [summary] = await store.listImages();
    expect(summary.usedBy).toEqual(["vm-1"]);
    expect(summary.usedBytes).toBe(4096);
    await expect(store.deleteImage(iso.id)).rejects.toBeInstanceOf(StoreError);

    // Deleting the machine keeps the ISO; then it can go.
    await store.deleteVm("vm-1");
    await store.deleteImage(iso.id);
    expect(await store.listImages()).toEqual([]);
  });
});
