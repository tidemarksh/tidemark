import {
  type Assets,
  type Machine,
  type MachineKind,
  type VmConfig,
  type VmStore,
  openAssets,
} from "@tidemarksh/sdk/vm";

// Where the VM's modules and the UEFI firmware are served (built by `cargo xtask wasm` and `cargo xtask firmware`
// into target/modules, the page's static files: each machine kind's in `<kind>/`).
const BASE = import.meta.env.BASE_URL;

/** The download module (TLS and the relay's protocol), for downloads through the relay. */
export const DOWNLOAD_WASM_URL = `${BASE}tidemark-download.wasm`;

/** The machine kinds this page serves (loaded before the page renders). */
let assets: Assets;

/** Read the machine kinds this page serves (`machines.json` and each kind's `machine.json`, and the light ones'). */
export async function loadKinds(): Promise<void> {
  assets = await openAssets(BASE);
}

/** The light kinds (x86-64's first), none if the page serves none (`cargo xtask linux <isa>`). */
export function machineLightKinds(): MachineKind[] {
  return assets.lightKinds;
}

/** The PC kinds, the usual one first. */
export function machineKinds(): MachineKind[] {
  return assets.kinds;
}

/** The kind of a machine's configuration: a light one it names, else the first kind for one that names none or one not
 *  served. */
export function machineKind(name: string): MachineKind {
  return assets.kind(name);
}

/** A VM module, for the disk tools every module has (images, hashes): the first kind's. */
export function wasmUrl(): string {
  return assets.toolsWasm;
}

/** The machine of a configuration, on the kind it names (not started). */
export function runMachine(config: VmConfig, store: VmStore): Machine {
  return assets.run(config, store);
}
