import { type DiskTools, type KindInfo as MachineKind, diskTools, listKinds } from "@tidemarksh/sdk";

// Where the VM's modules and the UEFI firmware are served (built by `cargo xtask wasm` and `cargo xtask firmware`
// into target/modules: each machine kind's in `<kind>/`): the page's static files, or where a build for the public
// site names (VITE_TIDEMARK_ASSETS: its file server, `cargo xtask dist`).
const BASE: string = import.meta.env.VITE_TIDEMARK_ASSETS ?? import.meta.env.BASE_URL;

/** Where the kinds' modules, firmware and kernels are served (the SDK's `assets`). */
export function assetsBase(): string {
  return new URL(BASE, location.href).href;
}

/** The machine kinds this page serves (loaded before the page renders). */
let kinds: MachineKind[] = [];
let lightKinds: MachineKind[] = [];

/** Read the machine kinds this page serves (`machines.json` and each kind's `machine.json`, and the light ones'). */
export async function loadKinds(): Promise<void> {
  ({ kinds, lightKinds } = await listKinds(assetsBase()));
}

/** The light kinds (x86-64's first), none if the page serves none (`cargo xtask linux <isa>`). */
export function machineLightKinds(): MachineKind[] {
  return lightKinds;
}

/** The PC kinds, the usual one first. */
export function machineKinds(): MachineKind[] {
  return kinds;
}

/** The kind of a machine's configuration: a light one it names, else the PC kind it names (by its name or one it had
 *  before), else the first (a machine saved before kinds were stored was of the first kind, the PC). */
export function machineKind(name: string): MachineKind {
  return (
    lightKinds.find((k) => k.kind === name) ??
    kinds.find((k) => k.kind === name || k.formerly.includes(name)) ??
    kinds[0]
  );
}

let toolsOf: Promise<DiskTools> | undefined;

/** The disk tools (on the first kind's module), made once. */
export function tools(): Promise<DiskTools> {
  return (toolsOf ??= diskTools(assetsBase()));
}
