import {
  type LightFiles,
  type MachineFiles,
  type MachineKind,
  kindFiles,
  kindOf,
  lightFiles as lightFilesAt,
  loadLightKinds,
  loadMachineKinds,
  machineFiles as machineFilesAt,
} from "@tidemarksh/machine";

// Where the VM's modules and the UEFI firmware are served (built by `cargo xtask wasm` and `cargo xtask firmware`
// into public/: each machine kind's in `<kind>/`): with the page, or where the build was told (VITE_TIDEMARK_ASSETS:
// the hosted site's directory of the release's version, which serves them with CORS).
const BASE: string = import.meta.env.VITE_TIDEMARK_ASSETS ?? import.meta.env.BASE_URL;

/** The download module (TLS and the relay's protocol), for downloads through the relay. */
export const DOWNLOAD_WASM_URL = `${BASE}tidemark-download.wasm`;

/** The machine kinds this page runs, the usual one first (loaded before the page renders). */
let kinds: MachineKind[] = [];

/** The light kinds this page runs (Linux on Tidemark's own kernel: `user/`), if it serves any. */
let lightKinds: MachineKind[] = [];

/** Read the machine kinds this page serves (`machines.json` and each kind's `machine.json`, and the light ones'). */
export async function loadKinds(): Promise<void> {
  [kinds, lightKinds] = await Promise.all([loadMachineKinds(BASE), loadLightKinds(BASE)]);
  lightKinds.sort((a, b) => Number(b.isa === "x86_64") - Number(a.isa === "x86_64"));
  if (kinds.length === 0) throw new Error("no machine kind is served (build them with `cargo xtask wasm`)");
}

/** The light kinds (x86-64's first), none if the page serves none (`cargo xtask linux <isa>`). */
export function machineLightKinds(): MachineKind[] {
  return lightKinds;
}

/** Where a light kind's modules are served: its kernels, its instruction set's engine, the devices'. */
export function lightFiles(kind: MachineKind): LightFiles {
  return lightFilesAt(BASE, kind);
}

export function machineKinds(): MachineKind[] {
  return kinds;
}

/** The kind of a machine's configuration: a light one it names, else the first kind for one that names none or one not
 *  served. */
export function machineKind(name: string): MachineKind {
  const light = lightKinds.find((k) => k.kind === name);
  return light ?? kindOf(kinds, name);
}

/** A VM module, for the disk tools every module has (images, hashes): the first kind's. */
export function wasmUrl(): string {
  return kindFiles(BASE, kinds[0]).wasm;
}

/** Where the files machines run on are served. */
export function machineFiles(): MachineFiles {
  return machineFilesAt(BASE, kinds);
}
