// A machine of the storage, as the SDK runs it: its saved configuration made into the SDK's options (its disks, the
// images they are over, its drives, its firmware's variables and saved state, its networks and their leases, the
// relay this browser is set to), and what it hands back kept in the storage again.

import {
  type DiskOption,
  type Machine,
  type MachineOptions,
  type Snapshot,
  createMachine,
  opfs,
} from "@tidemarksh/sdk";

import { madeCloudInitFiles, type VmConfig } from "./store/config.ts";
import { imagesBelow, placeOf } from "./store/images.ts";
import { parseSubnet } from "./store/network.ts";
import { readRelaySettings } from "./store/relay.ts";
import { SUSPEND_FILES, type VmStore } from "./store/store.ts";
import { assetsBase, machineKind } from "./wasm.ts";

/** The machine's file in the storage that holds its UEFI variables (as machines have kept it). */
const UEFI_VARS = "uefi-vars";

/** The machine of `config`, made from what the storage holds (not started). It goes on from its saved state if it was
 *  suspended, and keeps what it hands back (leases, a suspend's state) in the storage. */
export async function openMachine(store: VmStore, config: VmConfig): Promise<Machine> {
  const id = config.id;
  const at = (name: string) => opfs(store.vmFilePath(id, name).join("/"));
  const images = await store.listImages();
  const image = (imageId: string, what: string) => {
    if (!images.some((i) => i.id === imageId)) throw new Error(`the ${what} (${imageId}) is no longer in the storage`);
    return placeOf(store, imageId);
  };
  const disks: DiskOption[] = [];
  for (const diskId of config.disks) {
    disks.push({ file: image(diskId, "disk"), over: await imagesBelow(store, diskId) });
  }
  const networks = (await store.listNetworks()).map((summary) => summary.config);
  const nics = await Promise.all(
    config.nics.map(async (nic) => {
      const network = networks.find((n) => n.id === nic.network);
      if (network === undefined) throw new Error("a network card is plugged into a network that no longer exists");
      if (parseSubnet(network.subnet) === undefined)
        throw new Error(`the network "${network.name}" has no valid subnet`);
      return {
        mac: nic.mac,
        network: {
          id: network.id,
          subnet: network.subnet,
          services: network.services,
          internet: network.internet,
          leases: await store.readNetworkLeases(network.id),
          keepLeases: (leases: Uint8Array) => void store.writeNetworkLeases(network.id, leases),
        },
      };
    }),
  );
  // a suspended machine goes on from its saved state
  let restore: Snapshot | undefined;
  if (!(await store.getVm(id))?.record.suspendedAt) {
    // (a GPU renderer's contents from a save resumed before: not needed by a fresh start)
    await store.removeVmFile(id, SUSPEND_FILES.gpu);
  } else {
    const state = await store.readVmFile(id, SUSPEND_FILES.state);
    if (state === undefined) throw new Error("the machine's saved state is no longer in the storage");
    restore = {
      state: new Uint8Array(await state.arrayBuffer()),
      memory: at(SUSPEND_FILES.memory),
      gpu: at(SUSPEND_FILES.gpu),
    };
  }
  const relay = readRelaySettings();
  const ci = config.cloudInit;
  const files = ci === null ? null : madeCloudInitFiles(config, ci);
  const boot = config.kernelBoot;
  const options: MachineOptions = {
    kind: machineKind(config.machine).kind,
    uuid: id,
    hostname: config.name,
    assets: assetsBase(),
    cpus: config.cpu.count,
    memoryMib: config.memoryMib,
    ...(config.cpu.model !== "" ? { cpuModel: config.cpu.model } : {}),
    cpuFeatures: config.cpu.features,
    firmware: config.firmware,
    disks,
    cds: config.cdroms.map((isoId) => (isoId === null ? null : image(isoId, "ISO image"))),
    ...(boot === null
      ? {}
      : {
          kernelBoot: {
            kernel: image(boot.kernel, "kernel"),
            initrd: boot.initrd === null ? null : image(boot.initrd, "initial RAM disk"),
            cmdline: boot.cmdline,
          },
        }),
    fwCfg: config.fwCfg,
    smbiosStrings: config.smbiosStrings,
    bootOrder: config.bootOrder,
    screen: config.display === "screen" ? config.screenDevice : null,
    nics,
    net: relay === null ? null : { relay: relay.url, user: relay.user, password: relay.password },
    saveAt: at(SUSPEND_FILES.memory),
    varsAt: at(UEFI_VARS),
    ...(restore !== undefined ? { restore } : {}),
    ...(ci === null || files === null
      ? {}
      : {
          // (the files as this app shows them: what the fields make, or the user's own)
          cloudInit: {
            agent: false,
            userData: ci.custom.userData ?? files.userData,
            metaData: ci.custom.metaData ?? files.metaData,
            ...(ci.custom.networkConfig !== null ? { networkConfig: ci.custom.networkConfig } : {}),
            ...(ci.custom.vendorData !== null ? { vendorData: ci.custom.vendorData } : {}),
          },
        }),
  };
  const machine = await createMachine(options);
  // (the saved state is used: a later start begins afresh unless the machine is suspended again)
  machine.on("restored", () => void store.discardSuspended(id));
  return machine;
}

/** Suspend the machine and keep its saved state in the storage: its next start goes on from it. */
export async function suspendMachine(store: VmStore, config: VmConfig, machine: Machine): Promise<void> {
  const snapshot = await machine.suspend();
  await store.writeVmFile(config.id, SUSPEND_FILES.state, snapshot.state);
  await store.markSuspended(config.id);
}
