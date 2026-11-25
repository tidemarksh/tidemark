import { type MachineFiles, type MachineKind, kindFiles, kindOf, loadMachineKinds } from "@tidemarksh/runtime";

// Where the VM's modules and the UEFI firmware are served (built by `cargo xtask wasm` and `cargo xtask firmware`
// into public/: each machine kind's in `<kind>/`).
const BASE = import.meta.env.BASE_URL;

/** The download module (TLS and the relay's protocol), for downloads through the relay. */
export const DOWNLOAD_WASM_URL = `${BASE}tidemark-download.wasm`;

/** The machine kinds this page runs, the usual one first (loaded before the page renders). */
let kinds: MachineKind[] = [];

/** Read the machine kinds this page serves (`machines.json` and each kind's `machine.json`). */
export async function loadKinds(): Promise<void> {
  kinds = await loadMachineKinds(BASE);
  if (kinds.length === 0) throw new Error("no machine kind is served (build them with `cargo xtask wasm`)");
}

export function machineKinds(): MachineKind[] {
  return kinds;
}

/** The kind of a machine's configuration (the first kind for one that names none or one not served). */
export function machineKind(name: string): MachineKind {
  return kindOf(kinds, name);
}

/** A VM module, for the disk tools every module has (images, hashes): the first kind's. */
export function wasmUrl(): string {
  return kindFiles(BASE, kinds[0]).wasm;
}

/** Where the files machines run on are served. */
export function machineFiles(): MachineFiles {
  return {
    // (by each kind's name and the names it had before: a machine's settings may name either)
    kinds: Object.fromEntries(kinds.flatMap((k) => [k.kind, ...k.formerly].map((name) => [name, kindFiles(BASE, k)]))),
    virgl: `${BASE}gpu/virgl/virgl.mjs`,
    venus: `${BASE}gpu/venus/venus.mjs`,
  };
}
