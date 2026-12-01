// `@tidemarksh/sdk/vm`: what a VM product is made of, for an app that manages machines itself (the VM app is one):
// the machine kinds a site serves and how a configuration runs on them, the browser's storage of machines, images,
// disks and networks, configurations and their checks, the disk tools, the relay's settings, the screen. The SDK's
// `createMachine` is made from these too.

import { type Machine, type VmConfig, type VmStore, readRelaySettings, storePlaces } from "@tidemarksh/machine";

import { type Assets as Kinds, openAssets as openKinds } from "./kinds.ts";
import { webPlatform } from "./web-platform.ts";

/** The machine kinds a site serves, and the machines a configuration kept in the browser's storage runs. */
export interface Assets extends Omit<Kinds, "run"> {
  /** the machine of a configuration, on the kind it names, its disks in `store` (not started) */
  run(config: VmConfig, store: VmStore): Machine;
}

/** The machine kinds served below `base`. */
export async function openAssets(base: string): Promise<Assets> {
  const kinds = await openKinds(base, webPlatform);
  return {
    ...kinds,
    kind: (name) => kinds.kind(name),
    machineFiles: () => kinds.machineFiles(),
    lightFiles: (kind) => kinds.lightFiles(kind),
    // (the machine's places in the storage, and the relay as this browser sets it)
    run: (config, store) => kinds.run(config, { places: (c) => storePlaces(store, c), relay: readRelaySettings }),
  };
}

// The machine as it runs, its configuration, kinds and files
export type {
  BootDevice,
  CloudInit,
  CloudInitCustom,
  DisplayMode,
  Firmware,
  FwCfgItem,
  KernelBoot,
  LightFiles,
  Machine,
  MachineFiles,
  MachineKind,
  MachineState,
  Nic,
  OsType,
  ScreenDevice,
  VmConfig,
} from "@tidemarksh/machine";
export {
  BOOT_DEVICES,
  CLOUD_INIT_FILES,
  LIMITS,
  NO_CUSTOM_FILES,
  attachScreen,
  madeCloudInitFiles,
  newMac,
  newVmConfig,
  validateVmConfig,
} from "@tidemarksh/machine";

// The browser's storage: machines, images, disks, networks; a machine's lock and status between tabs
export type { ImageKind, ImageSummary, VmCommandName, VmSummary } from "@tidemarksh/machine";
export {
  VmStatusChannel,
  VmStore,
  acquireVmLock,
  hostInfo,
  requestPersistentStorage,
  storageInfo,
} from "@tidemarksh/machine";
export type { HostInfo } from "@tidemarksh/machine";

// Networks
export type { NetworkConfig, NetworkSummary } from "@tidemarksh/machine";
export { NETWORK_LIMITS, newNetworkConfig, parseSubnet, subnetPlan, validateNetworkConfig } from "@tidemarksh/machine";

// The relay, and fetching through it
export type { RelayLink, RelaySettings, UrlCheck } from "@tidemarksh/machine";
export {
  checkRelayUrl,
  checkUrl,
  checkUrlThroughRelay,
  downloadThroughRelay,
  readRelaySettings,
  testRelay,
  writeRelaySettings,
} from "@tidemarksh/machine";

// The disk tools (in a VM module: `Assets.toolsWasm`)
export type { RawTarget } from "@tidemarksh/system";
export { createDisk, diskFromImage, exportDiskRaw, growDisk, hashPassword, importDisk } from "@tidemarksh/system";
