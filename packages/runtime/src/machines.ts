// The machine kinds a page can run, as each kind's crate describes itself: `machines.json` lists them, and each kind's
// `machine.json` (beside its module, in `<kind>/`) says what it offers. `cargo xtask wasm` writes both.

import type { Firmware, ScreenDevice } from "./config.ts";

/** What a machine kind offers. */
export interface MachineKind {
  /** its name in files and settings (its files are in `<kind>/`): `<instruction set>-<QEMU's name of the machine>` */
  kind: string;
  /** the names it had before: a machine whose settings name one of them is of this kind */
  formerly: string[];
  /** its name for people */
  name: string;
  /** one line about it */
  description: string;
  /** the firmware it can start with */
  firmware: Firmware[];
  /** the screens it can have, the usual one first */
  screens: ScreenDevice[];
  /** the CPU models it can present, the usual one, and the features it may add to them */
  cpuModels: string[];
  cpuModel: string;
  cpuFeatures: string[];
  /** the kernel's arguments for its console on the serial port, for a kernel started directly */
  kernelConsole: string;
  /** it gives the guest SMBIOS tables (OEM strings reach the guest) */
  smbios: boolean;
  /** the prefix of the module's exports that translated code imports as its runtime functions */
  runtime: string;
}

/** The files of one machine kind: its module, the UEFI firmware's code and its empty variable store. */
export interface KindFiles {
  wasm: string;
  firmwareCode: string;
  firmwareVars: string;
  /** the VM's module for a machine of more than 4 GiB of guest memory (its guest memory is 64-bit) */
  wasm64: string;
  /** the prefix of its runtime functions' exports */
  runtime: string;
}

/** Where the kind's files are served, below `base` (the page's base URL). */
export function kindFiles(base: string, kind: MachineKind): KindFiles {
  return {
    wasm: `${base}${kind.kind}/tidemark.wasm`,
    wasm64: `${base}${kind.kind}/tidemark-64.wasm`,
    firmwareCode: `${base}${kind.kind}/firmware/code.fd`,
    firmwareVars: `${base}${kind.kind}/firmware/vars.fd`,
    runtime: kind.runtime,
  };
}

/** The machine kinds served below `base`, in the order `machines.json` lists them (the first is the usual one). */
export async function loadMachineKinds(base: string): Promise<MachineKind[]> {
  const get = async <T>(url: string): Promise<T> => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`${url}: ${response.status} ${response.statusText}`);
    return (await response.json()) as T;
  };
  const names = await get<string[]>(`${base}machines.json`);
  return Promise.all(names.map((name) => get<MachineKind>(`${base}${name}/machine.json`)));
}

/**
 * The kind of a machine: the one its configuration names (by its name or one it had before), or the first if it names
 * none (a machine saved before kinds were stored was of the first kind, the PC, then the only one) or one this page
 * does not have.
 */
export function kindOf(kinds: MachineKind[], name: string): MachineKind {
  return kinds.find((k) => k.kind === name || k.formerly.includes(name)) ?? kinds[0];
}
