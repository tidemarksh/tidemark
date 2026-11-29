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
  /** its instruction set: the engine's module it runs on */
  isa: string;
  /**
   * A light machine: Linux programs on Tidemark's own Linux kernel, with no PC emulated (the program product,
   * `@tidemarksh/user`): no firmware, no screen (a text terminal), no CPU model. Its kernels and description are in
   * `user/<isa>/` (`cargo xtask linux <isa>`), the list of them in `user/machines.json`.
   */
  light?: boolean;
}

/** The files of one machine kind: its module, its engine's, the UEFI firmware's code and its empty variable store. */
export interface KindFiles {
  wasm: string;
  firmwareCode: string;
  firmwareVars: string;
  /** the machine's module for a machine of more than 4 GiB of guest memory (its guest memory is 64-bit) */
  wasm64: string;
  /** its instruction set's engine's module, for a 32-bit and a 64-bit guest memory */
  engine: string;
  engine64: string;
}

/** Where the kind's files are served, below `base` (the page's base URL). */
export function kindFiles(base: string, kind: MachineKind): KindFiles {
  return {
    wasm: `${base}${kind.kind}/tidemark.wasm`,
    wasm64: `${base}${kind.kind}/tidemark-64.wasm`,
    firmwareCode: `${base}${kind.kind}/firmware/code.fd`,
    firmwareVars: `${base}${kind.kind}/firmware/vars.fd`,
    engine: `${base}engine/${kind.isa}/engine.wasm`,
    engine64: `${base}engine/${kind.isa}/engine-64.wasm`,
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

/** The light kinds served below `base` (`user/machines.json`; none if it is not there). */
export async function loadLightKinds(base: string): Promise<MachineKind[]> {
  const response = await fetch(`${base}user/machines.json`);
  if (!response.ok) return [];
  const names = (await response.json()) as string[];
  return Promise.all(
    names.map(async (name) => {
      const isa = name.replace(/-light$/, "");
      const r = await fetch(`${base}user/${isa}/machine.json`);
      if (!r.ok) throw new Error(`${base}user/${isa}/machine.json: ${r.status} ${r.statusText}`);
      return (await r.json()) as MachineKind;
    }),
  );
}

/**
 * The kind of a machine: the one its configuration names (by its name or one it had before), or the first if it names
 * none (a machine saved before kinds were stored was of the first kind, the PC, then the only one) or one this page
 * does not have.
 */
export function kindOf(kinds: MachineKind[], name: string): MachineKind {
  return kinds.find((k) => k.kind === name || k.formerly.includes(name)) ?? kinds[0];
}

/** Where the files machines run on are served from `base`: each kind's (by its name and the names it had before: a
 *  machine's settings may name either), and the GPU renderers'. */
export interface MachineFiles {
  kinds: Record<string, KindFiles>;
  /** the guest OpenGL renderer's module (a VirGL GPU's; its wasm beside it) */
  virgl: string;
  /** the guest Vulkan renderer's module */
  venus: string;
}

export function machineFiles(base: string, kinds: MachineKind[]): MachineFiles {
  return {
    kinds: Object.fromEntries(kinds.flatMap((k) => [k.kind, ...k.formerly].map((name) => [name, kindFiles(base, k)]))),
    virgl: `${base}gpu/virgl/virgl.mjs`,
    venus: `${base}gpu/venus/venus.mjs`,
  };
}

/** Where a light kind's modules are served from `base`: its kernels (for a 32-bit and a 64-bit guest memory), its
 *  instruction set's engine, the devices', the GPU renderers'. */
export interface LightFiles {
  kernel32: string;
  kernel64: string;
  engine32: string;
  engine64: string;
  devices32: string;
  devices64: string;
  virgl: string;
  venus: string;
}

export function lightFiles(base: string, kind: MachineKind): LightFiles {
  return {
    kernel32: `${base}user/${kind.isa}/vmlinux.wasm`,
    kernel64: `${base}user/${kind.isa}/vmlinux-64.wasm`,
    engine32: `${base}engine/${kind.isa}/engine.wasm`,
    engine64: `${base}engine/${kind.isa}/engine-64.wasm`,
    devices32: `${base}user/devices.wasm`,
    devices64: `${base}user/devices-64.wasm`,
    virgl: `${base}gpu/virgl/virgl.mjs`,
    venus: `${base}gpu/venus/venus.mjs`,
  };
}
