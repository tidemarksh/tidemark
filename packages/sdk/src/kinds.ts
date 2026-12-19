// The machine kinds a site (or the npm package, or the build's target/modules) serves, the files each runs on, and
// how a configuration runs on them: the PC machine (`@tidemarksh/system`) or the light machine (`@tidemarksh/user`),
// in a page or in a Node.js program alike.

import {
  type LightFiles,
  type Machine,
  type MachineFiles,
  type MachineKind,
  type MachinePlaces,
  type RelaySettings,
  type VmConfig,
  kindFiles,
  kindOf,
  lightFiles,
  machineFiles,
} from "@tidemarksh/machine";
import { createMachine as createSystemMachine } from "@tidemarksh/system";
import { UserMachine } from "@tidemarksh/user/machine";

import type { Platform } from "./platform.ts";

/** The machine kinds served below `base`, and the machines they run. */
export interface Assets {
  readonly base: string;
  /** the PC kinds, the usual one first */
  readonly kinds: MachineKind[];
  /** the light kinds (Linux on Tidemark's own kernel), x86-64's first; none if none is served */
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
  /** zstd's decoder, for a prepared machine's saved memory */
  readonly unzstdWasm: string;
  /** the machine of a configuration, on the kind it names (not started) */
  run(
    config: VmConfig,
    how: { places: (config: VmConfig) => MachinePlaces; relay: () => RelaySettings | null },
  ): Machine;
}

const assetsCache = new WeakMap<Platform, Map<string, Promise<Assets>>>();

/** The kinds served below `base` (`own`: the program named no place, so the platform's own, whose kernels may be
 *  elsewhere). */
export function openAssets(base: string, platform: Platform, own = false): Promise<Assets> {
  let byKey = assetsCache.get(platform);
  if (byKey === undefined) {
    byKey = new Map();
    assetsCache.set(platform, byKey);
  }
  const key = `${base}|${own ? "1" : "0"}`;
  let cached = byKey.get(key);
  if (cached !== undefined) return cached;
  cached = loadAssets(base, platform, own);
  cached.catch(() => byKey.delete(key));
  byKey.set(key, cached);
  return cached;
}

async function loadAssets(base: string, platform: Platform, own = false): Promise<Assets> {
  const json = async <T>(path: string): Promise<T> =>
    JSON.parse(new TextDecoder().decode(await platform.bytes(`${base}${path}`))) as T;
  const [kinds, lightKinds] = await Promise.all([
    json<string[]>("machines.json").then((names) =>
      Promise.all(names.map((n) => json<MachineKind>(`${n}/machine.json`))),
    ),
    json<string[]>("user/machines.json").then(
      (names) => Promise.all(names.map((n) => json<MachineKind>(`user/${n.replace(/-light$/, "")}/machine.json`))),
      // (a site that serves no light kind)
      () => [] as MachineKind[],
    ),
  ]);
  if (kinds.length === 0) throw new Error(`no machine kind is served at ${base} (cargo xtask wasm builds them)`);
  lightKinds.sort((a, b) => Number(b.isa === "x86_64") - Number(a.isa === "x86_64"));
  const assets: Assets = {
    base,
    kinds,
    lightKinds,
    kind: (name) => lightKinds.find((k) => k.kind === name) ?? kindOf(kinds, name),
    machineFiles: () => machineFiles(base, kinds),
    lightFiles: (kind) => platform.lightFiles(kind, lightFiles(base, kind), own),
    toolsWasm: kindFiles(base, kinds[0]).wasm,
    downloadWasm: `${base}tidemark-download.wasm`,
    unzstdWasm: `${base}tidemark-unzstd.wasm`,
    run(config, how) {
      const kind = assets.kind(config.machine);
      const bytes = platform.moduleBytes;
      if (kind.light) {
        return new UserMachine(config, assets.lightFiles(kind), {
          ...how,
          ...(platform.spawn ? { spawn: platform.spawn } : {}),
          ...(bytes ? { bytes } : {}),
        });
      }
      const threads = platform.threads;
      return createSystemMachine(config, {
        files: assets.machineFiles(),
        ...how,
        ...(threads ? { thread: () => threads.machine() } : {}),
        ...(bytes ? { bytes: (url: string) => bytes(url) } : {}),
      });
    },
  };
  return assets;
}
