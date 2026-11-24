import { describe, expect, it } from "vite-plus/test";

import { VM_CONFIG_VERSION, newVmConfig } from "./config.ts";
import { newNetworkConfig } from "./network.ts";
import { memoryDirectory } from "./directory.ts";
import { StoreError, VmStore } from "./store.ts";
import { FULL_KIND } from "./test-kinds.ts";

async function freshStore() {
  return VmStore.open(memoryDirectory());
}

/** A disk as `createDisk` makes it, with stand-in bytes (the image format is the wasm module's, not tested here). */
function standInDisk(store: VmStore, name: string, sizeBytes: number) {
  return store.addImage("disk", name, { type: "new" }, async ({ directory, file }) => {
    await directory.write(file, "");
    return sizeBytes;
  });
}

describe("VmStore", () => {
  it("creates, lists, updates and deletes machines", async () => {
    const store = await freshStore();
    const disk = await standInDisk(store, "debian disk", 8 * 2 ** 30);
    await store.createVm({ ...newVmConfig("vm-1", "debian", FULL_KIND), disks: [disk.id] });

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
    await store.createVm(newVmConfig("vm-1", "debian", FULL_KIND));
    await expect(store.createVm(newVmConfig("vm-2", "Debian", FULL_KIND))).rejects.toBeInstanceOf(StoreError);
  });

  it("imports an ISO, reports its use, and refuses to delete it while attached", async () => {
    const store = await freshStore();
    const progress: number[] = [];
    const iso = await store.importImage("iso", { file: new File([new Uint8Array(4096)], "installer.iso") }, (bytes) =>
      progress.push(bytes),
    );
    expect(iso).toMatchObject({ kind: "iso", name: "installer.iso", sizeBytes: 4096 });
    expect(progress.at(-1)).toBe(4096);

    await store.createVm({ ...newVmConfig("vm-1", "debian", FULL_KIND), cdroms: [iso.id] });
    const [summary] = await store.listImages();
    expect(summary.usedBy).toEqual(["vm-1"]);
    expect(summary.usedBytes).toBe(4096);
    await expect(store.deleteImage(iso.id)).rejects.toBeInstanceOf(StoreError);

    // Deleting the machine keeps the ISO; then it can go.
    await store.deleteVm("vm-1");
    await store.deleteImage(iso.id);
    expect(await store.listImages()).toEqual([]);
  });

  it("keeps boot files in use while a machine boots from them, and keeps them when the machine goes", async () => {
    const store = await freshStore();
    const kernel = await store.importImage("boot", { file: new File([new Uint8Array(512)], "vmlinuz") });
    const initrd = await store.importImage("boot", { file: new File([new Uint8Array(256)], "initrd.img") });
    await store.createVm({
      ...newVmConfig("vm-1", "direct", FULL_KIND),
      kernelBoot: { kernel: kernel.id, initrd: initrd.id, cmdline: "console=ttyS0" },
    });
    const images = await store.listImages();
    expect(images.map((image) => [image.name, image.kind, image.usedBy])).toEqual([
      ["initrd.img", "boot", ["vm-1"]],
      ["vmlinuz", "boot", ["vm-1"]],
    ]);
    await expect(store.deleteImage(kernel.id)).rejects.toBeInstanceOf(StoreError);
    await store.deleteVm("vm-1");
    expect(await store.listImages()).toHaveLength(2);
  });

  it("leaves nothing behind when an image cannot be made", async () => {
    const store = await freshStore();
    const failing = store.addImage("disk", "broken", { type: "new" }, async ({ directory, file }) => {
      await directory.write(file, "half");
      throw new Error("no room");
    });
    await expect(failing).rejects.toThrow("no room");
    expect(await store.listImages()).toEqual([]);
  });

  it("makes a default network on first use, and refuses to delete a network in use", async () => {
    const store = await freshStore();
    const [first] = await store.listNetworks();
    expect(first.config.name).toBe("Default");
    expect(first.config.subnet).toBe("10.0.1.0/24");

    const lab = newNetworkConfig("net-lab", "Lab", [first.config.subnet]);
    expect(lab.subnet).toBe("10.0.2.0/24");
    await store.createNetwork(lab);
    await expect(store.createNetwork(newNetworkConfig("net-x", "lab", []))).rejects.toBeInstanceOf(StoreError);

    await store.createVm({
      ...newVmConfig("vm-1", "router", FULL_KIND),
      nics: [
        { network: first.config.id, mac: "02:00:00:00:00:01" },
        { network: "net-lab", mac: "02:00:00:00:00:02" },
      ],
    });
    const lists = await store.listNetworks();
    expect(lists.map((network) => [network.config.name, network.usedBy])).toEqual([
      ["Default", ["vm-1"]],
      ["Lab", ["vm-1"]],
    ]);
    await expect(store.deleteNetwork("net-lab")).rejects.toBeInstanceOf(StoreError);
    await expect(
      store.createVm({
        ...newVmConfig("vm-2", "lost", FULL_KIND),
        nics: [{ network: "nowhere", mac: "02:00:00:00:00:03" }],
      }),
    ).rejects.toBeInstanceOf(StoreError);

    await store.deleteVm("vm-1");
    await store.deleteNetwork("net-lab");
    expect((await store.listNetworks()).map((network) => network.config.name)).toEqual(["Default"]);
  });

  it("migrates a version 1 machine when it is read", async () => {
    const root = memoryDirectory();
    const store = await VmStore.open(root);
    const { nics: _nics, kernelBoot: _boot, ...rest } = newVmConfig("vm-old", "old", FULL_KIND);
    const directory = (await (await root.directory("vms", { create: true }))!.directory("vm-old", { create: true }))!;
    await directory.write("config.json", JSON.stringify({ ...rest, version: 1, network: "local" }));
    const [vm] = await store.listVms();
    expect(vm.config.version).toBe(VM_CONFIG_VERSION);
    expect(vm.config.nics).toHaveLength(1);
    const [network] = await store.listNetworks();
    expect(vm.config.nics[0].network).toBe(network.config.id);
    // Written back in the new shape.
    expect(JSON.parse(await (await directory.read("config.json"))!.text()).version).toBe(VM_CONFIG_VERSION);
  });
});
