// `@tidemarksh/sdk/vm`: what a VM product is made of, for an app that manages machines itself (the VM app is one):
// the machine kinds a site serves and how a configuration runs on them, the browser's storage of machines, images,
// disks and networks, configurations and their checks, the disk tools, the relay's settings, the screen. The SDK's
// `createMachine` is made from these too.

import {
  type LightFiles,
  type Machine,
  type MachineFiles,
  type MachineKind,
  type VmConfig,
  type VmStore,
  kindFiles,
  kindOf,
  lightFiles,
  loadLightKinds,
  loadMachineKinds,
  machineFiles,
  readRelaySettings,
  storePlaces,
} from "@tidemarksh/machine";
import { createMachine as createSystemMachine } from "@tidemarksh/system";
import { UserMachine } from "@tidemarksh/user/machine";

/** The machine kinds a site serves (below `base`, in the layout of the build's target/modules: `machines.json`, each
 *  kind's `machine.json`, modules, firmware and kernels), and the machines they run. */
export interface Assets {
  readonly base: string;
  /** the PC kinds, the usual one first */
  readonly kinds: MachineKind[];
  /** the light kinds (Linux on Tidemark's own kernel), none if the site serves none */
  readonly lightKinds: MachineKind[];
  /** the kind a configuration names: a light one, else a PC one (the first for a name not served) */
  kind(name: string): MachineKind;
  /** the files a PC machine runs on */
  machineFiles(): MachineFiles;
  /** the files a light kind runs on */
  lightFiles(kind: MachineKind): LightFiles;
  /** a VM module, for the disk tools every module has (images, hashes, disks): the first kind's */
  readonly toolsWasm: string;
  /** the download module (TLS and the relay's protocol), for downloads through the relay */
  readonly downloadWasm: string;
  /** the machine of a configuration, on the kind it names, its disks in `store` (not started) */
  run(config: VmConfig, store: VmStore): Machine;
}

/** The machine kinds served below `base`. `light`: where a light kind's files are, when not below `base` (the npm
 *  package's kernels are in packages of their own). */
export async function openAssets(
  base: string,
  light: (kind: MachineKind, files: LightFiles) => LightFiles = (_, f) => f,
): Promise<Assets> {
  const [kinds, lightKinds] = await Promise.all([loadMachineKinds(base), loadLightKinds(base)]);
  if (kinds.length === 0) throw new Error(`no machine kind is served at ${base} (cargo xtask wasm builds them)`);
  // (x86-64's light kind first)
  lightKinds.sort((a, b) => Number(b.isa === "x86_64") - Number(a.isa === "x86_64"));
  const assets: Assets = {
    base,
    kinds,
    lightKinds,
    kind: (name) => lightKinds.find((k) => k.kind === name) ?? kindOf(kinds, name),
    machineFiles: () => machineFiles(base, kinds),
    lightFiles: (kind) => light(kind, lightFiles(base, kind)),
    toolsWasm: kindFiles(base, kinds[0]).wasm,
    downloadWasm: `${base}tidemark-download.wasm`,
    run(config, store) {
      const kind = assets.kind(config.machine);
      // (the machine's places in the storage, and the relay as this browser sets it)
      const options = { places: (c: VmConfig) => storePlaces(store, c), relay: readRelaySettings };
      return kind.light
        ? new UserMachine(config, assets.lightFiles(kind), options)
        : createSystemMachine(config, { files: assets.machineFiles(), ...options });
    },
  };
  return assets;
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
