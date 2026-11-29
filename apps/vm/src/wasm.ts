import { type MachineKind, kindFiles, kindOf, loadLightKinds, loadMachineKinds } from "@tidemarksh/machine";
import { type MachineFiles } from "@tidemarksh/system";
import type { UserFiles } from "@tidemarksh/user/machine";

// Where the VM's modules and the UEFI firmware are served (built by `cargo xtask wasm` and `cargo xtask firmware`
// into public/: each machine kind's in `<kind>/`).
const BASE = import.meta.env.BASE_URL;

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
export function lightFiles(kind: MachineKind): UserFiles {
  return {
    kernel32: `${BASE}user/${kind.isa}/vmlinux.wasm`,
    kernel64: `${BASE}user/${kind.isa}/vmlinux-64.wasm`,
    engine32: `${BASE}engine/${kind.isa}/engine.wasm`,
    engine64: `${BASE}engine/${kind.isa}/engine-64.wasm`,
    devices32: `${BASE}user/devices.wasm`,
    devices64: `${BASE}user/devices-64.wasm`,
    virgl: `${BASE}gpu/virgl/virgl.mjs`,
    venus: `${BASE}gpu/venus/venus.mjs`,
  };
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
  return {
    // (by each kind's name and the names it had before: a machine's settings may name either)
    kinds: Object.fromEntries(kinds.flatMap((k) => [k.kind, ...k.formerly].map((name) => [name, kindFiles(BASE, k)]))),
    virgl: `${BASE}gpu/virgl/virgl.mjs`,
    venus: `${BASE}gpu/venus/venus.mjs`,
  };
}
