// The saved machines and images of this browser.
//
// Layout of the store's root directory:
//
//   vms/<id>/config.json     the machine's configuration (VmConfig): the user's choices only
//   vms/<id>/record.json     facts about the machine that are not choices (VmRecord)
//   networks/<id>/config.json  a virtual network (NetworkConfig)
//   images/<id>/meta.json    an image's description (ImageMeta)
//   images/<id>/data         an image's bytes: a disk in the qcow2 format (made and read by the VM's wasm module,
//                            vm/images.ts); an ISO or a boot file as it is

import { type VmConfig, VM_CONFIG_VERSION, migrateVmConfig } from "./config.ts";
import { type StoreDirectory, openOpfsRoot } from "./directory.ts";
import { fileNameOf } from "./file-name.ts";
import { DEFAULT_NETWORK_NAME, type NetworkConfig, NETWORK_CONFIG_VERSION, newNetworkConfig } from "./network.ts";
import { readRelaySettings } from "./relay.ts";

/** An installer's ISO, a machine's disk, a file to boot directly (a kernel, an initrd), or a cloud image kept as it
 *  was downloaded: the base each new machine's disk is copied from. */
export type ImageKind = "iso" | "disk" | "boot" | "cloud";
/** The kinds kept as they are, copied in. */
export type PlainImageKind = Exclude<ImageKind, "disk">;

export type ImageSource =
  | { type: "file"; fileName: string }
  | { type: "url"; url: string }
  | { type: "new" }
  /** a disk made from a kept image (a cloud image written anew as a disk, once, for the machines made from it) */
  | { type: "image"; id: string };

export interface ImageMeta {
  id: string;
  kind: ImageKind;
  name: string;
  /** For a disk, its capacity as the guest sees it; for an ISO, the size of the file. */
  sizeBytes: number;
  source: ImageSource;
  createdAt: string;
  /** a disk over another (a qcow2 backing file): the image it reads where it holds nothing of its own */
  below?: string;
  /** a copy of the file at `url` (`size` bytes), filled as it is read (remote.ts); only read, as an image below */
  remote?: { url: string; size: number };
}

export interface ImageSummary extends ImageMeta {
  /** Bytes the image takes in the browser's storage. */
  usedBytes: number;
  /** Ids of the machines that attach it. */
  usedBy: string[];
}

export interface VmRecord {
  createdAt: string;
  lastStartedAt: string | null;
  /** When the machine was suspended (its state saved, in `SUSPEND_FILES`): the next start resumes it. */
  suspendedAt?: string | null;
}

/** The files of a suspended machine's saved state, in its directory: guest memory, and the machine's state. */
export const SUSPEND_FILES = { memory: "suspend-memory", state: "suspend-state", gpu: "suspend-memory.gpu" } as const;

export interface VmSummary {
  config: VmConfig;
  record: VmRecord;
  /** Bytes the machine's disks take in the browser's storage. */
  diskUsedBytes: number;
  /** Sum of the capacities of the machine's disks. */
  diskCapacityBytes: number;
}

export interface NetworkSummary {
  config: NetworkConfig;
  /** Ids of the machines with a card plugged into it. */
  usedBy: string[];
}

export type ImportSource = { file: File } | { url: string; name?: string };

/** The store refuses an operation that would leave it inconsistent (a name taken twice, an image still in use). */
export class StoreError extends Error {
  override name = "StoreError";
}

const VMS = "vms";
const IMAGES = "images";
const NETWORKS = "networks";
const CONFIG = "config.json";
/** A network's leases (`networks/<id>/leases`). */
const LEASES = "leases";
const RECORD = "record.json";
const META = "meta.json";
const DATA = "data";
/** a remote image's record of the pieces it holds */
const FETCHED = "fetched";

async function readJson<T>(directory: StoreDirectory, name: string): Promise<T | undefined> {
  const blob = await directory.read(name);
  return blob === undefined ? undefined : (JSON.parse(await blob.text()) as T);
}

async function writeJson(directory: StoreDirectory, name: string, value: unknown): Promise<void> {
  await directory.write(name, JSON.stringify(value, null, 2));
}

function now(): string {
  return new Date().toISOString();
}

export class VmStore {
  private constructor(private readonly root: StoreDirectory) {}

  /** The store in `root`, or in this origin's OPFS when none is given. */
  static async open(root?: StoreDirectory): Promise<VmStore> {
    return new VmStore(root ?? (await openOpfsRoot()));
  }

  private async vmsDirectory(): Promise<StoreDirectory> {
    return (await this.root.directory(VMS, { create: true }))!;
  }

  private async imagesDirectory(): Promise<StoreDirectory> {
    return (await this.root.directory(IMAGES, { create: true }))!;
  }

  private async networksDirectory(): Promise<StoreDirectory> {
    return (await this.root.directory(NETWORKS, { create: true }))!;
  }

  /** Every saved machine configuration, in the current shape (older saves are migrated and written back). */
  private async readVmConfigs(): Promise<{ config: VmConfig; directory: StoreDirectory }[]> {
    const vms = await this.vmsDirectory();
    const found: { config: VmConfig; directory: StoreDirectory }[] = [];
    for (const entry of await vms.list()) {
      if (entry.kind !== "directory") continue;
      const directory = (await vms.directory(entry.name))!;
      const saved = await readJson<VmConfig>(directory, CONFIG);
      if (saved !== undefined) found.push({ config: saved, directory });
    }
    if (found.every((vm) => vm.config.version === VM_CONFIG_VERSION)) return found;
    const fallback = (await this.ensureDefaultNetwork()).id;
    const macs = found.flatMap((vm) => (vm.config.nics ?? []).map((nic) => nic.mac));
    for (const vm of found) {
      if (vm.config.version === VM_CONFIG_VERSION) continue;
      vm.config = migrateVmConfig(vm.config, fallback, macs);
      macs.push(...vm.config.nics.map((nic) => nic.mac));
      await writeJson(vm.directory, CONFIG, vm.config);
    }
    return found;
  }

  async listVms(): Promise<VmSummary[]> {
    const images = new Map((await this.listImages()).map((image) => [image.id, image]));
    const summaries: VmSummary[] = [];
    for (const { config, directory } of await this.readVmConfigs()) {
      const record = (await readJson<VmRecord>(directory, RECORD)) ?? { createdAt: "", lastStartedAt: null };
      const disks = config.disks.map((id) => images.get(id)).filter((disk) => disk !== undefined);
      summaries.push({
        config,
        record,
        diskUsedBytes: disks.reduce((sum, disk) => sum + disk.usedBytes, 0),
        diskCapacityBytes: disks.reduce((sum, disk) => sum + disk.sizeBytes, 0),
      });
    }
    return summaries.sort((a, b) => a.config.name.localeCompare(b.config.name));
  }

  async getVm(id: string): Promise<VmSummary | undefined> {
    return (await this.listVms()).find((vm) => vm.config.id === id);
  }

  private async checkName(config: VmConfig): Promise<void> {
    const name = config.name.trim().toLowerCase();
    const others = (await this.listVms()).filter((vm) => vm.config.id !== config.id);
    if (others.some((vm) => vm.config.name.trim().toLowerCase() === name)) {
      throw new StoreError(`Another machine is already called "${config.name}".`);
    }
  }

  private async checkNetworks(config: VmConfig): Promise<void> {
    const ids = new Set((await this.listNetworkConfigs()).map((network) => network.id));
    if (config.nics.some((nic) => !ids.has(nic.network))) {
      throw new StoreError("A network card is plugged into a network that does not exist.");
    }
  }

  async createVm(config: VmConfig): Promise<void> {
    // The type says the version is right; a configuration read from an older or newer save may still say otherwise.
    const version: number = config.version;
    if (version !== VM_CONFIG_VERSION) throw new StoreError(`Unknown configuration version ${version}.`);
    await this.checkName(config);
    await this.checkNetworks(config);
    const vms = await this.vmsDirectory();
    if ((await vms.directory(config.id)) !== undefined) throw new StoreError(`A machine with id ${config.id} exists.`);
    const directory = (await vms.directory(config.id, { create: true }))!;
    await writeJson(directory, CONFIG, config);
    await writeJson(directory, RECORD, { createdAt: now(), lastStartedAt: null } satisfies VmRecord);
  }

  /**
   * Replace a machine's configuration. The caller makes sure the machine is not running. A suspended machine keeps
   * its hardware (as Proxmox locks a suspended machine): only its name and notes change.
   */
  async updateVm(config: VmConfig): Promise<void> {
    await this.checkName(config);
    await this.checkNetworks(config);
    const directory = await (await this.vmsDirectory()).directory(config.id);
    if (directory === undefined) throw new StoreError(`No machine with id ${config.id}.`);
    const record = await readJson<VmRecord>(directory, RECORD);
    if (record?.suspendedAt) {
      const before = await readJson<VmConfig>(directory, CONFIG);
      const hardware = (c: VmConfig | undefined) => JSON.stringify({ ...c, name: "", notes: "" });
      if (hardware(before) !== hardware(config)) {
        throw new StoreError(
          `"${config.name}" is suspended: start it, or power it off to discard its saved state, before changing it.`,
        );
      }
    }
    await writeJson(directory, CONFIG, config);
  }

  /** The machine's state was saved (Suspend): its next start resumes it. */
  async markSuspended(id: string): Promise<void> {
    const directory = await (await this.vmsDirectory()).directory(id);
    if (directory === undefined) return;
    const record = (await readJson<VmRecord>(directory, RECORD)) ?? { createdAt: now(), lastStartedAt: null };
    await writeJson(directory, RECORD, { ...record, suspendedAt: now() } satisfies VmRecord);
  }

  /** Drop a suspended machine's saved state (used by its resume, or discarded): it starts afresh next time. The GPU
   *  renderer's contents stay: the GPU worker reads them after the machine says it was restored (they go when it
   *  starts afresh, `removeVmFile`, and a new Suspend writes them anew). */
  async discardSuspended(id: string): Promise<void> {
    const directory = await (await this.vmsDirectory()).directory(id);
    if (directory === undefined) return;
    const record = await readJson<VmRecord>(directory, RECORD);
    if (record?.suspendedAt) await writeJson(directory, RECORD, { ...record, suspendedAt: null } satisfies VmRecord);
    for (const name of [SUSPEND_FILES.memory, SUSPEND_FILES.state]) {
      try {
        await directory.remove(name);
      } catch {
        // (not there)
      }
    }
  }

  async markStarted(id: string): Promise<void> {
    const directory = await (await this.vmsDirectory()).directory(id);
    if (directory === undefined) return;
    const record = (await readJson<VmRecord>(directory, RECORD)) ?? { createdAt: now(), lastStartedAt: null };
    await writeJson(directory, RECORD, { ...record, lastStartedAt: now() } satisfies VmRecord);
  }

  /** Remove a machine. Its disks go with it unless `keepDisks` is set; ISOs always stay. */
  async deleteVm(id: string, options?: { keepDisks?: boolean }): Promise<void> {
    const vm = await this.getVm(id);
    if (vm === undefined) return;
    await (await this.vmsDirectory()).remove(id);
    if (!options?.keepDisks) {
      const images = await this.imagesDirectory();
      for (const disk of vm.config.disks) await images.remove(disk);
    }
  }

  async listImages(): Promise<ImageSummary[]> {
    const images = await this.imagesDirectory();
    const usage = new Map<string, string[]>();
    for (const { config } of await this.readVmConfigs()) {
      const boot = config.kernelBoot === null ? [] : [config.kernelBoot.kernel, config.kernelBoot.initrd];
      for (const id of new Set([...config.disks, ...config.cdroms, ...boot])) {
        if (id === null) continue;
        usage.set(id, [...(usage.get(id) ?? []), config.id]);
      }
    }
    const summaries: ImageSummary[] = [];
    for (const entry of await images.list()) {
      if (entry.kind !== "directory") continue;
      const directory = (await images.directory(entry.name))!;
      const meta = await readJson<ImageMeta>(directory, META);
      if (meta === undefined) continue;
      const data = await directory.read(DATA);
      summaries.push({ ...meta, usedBytes: data?.size ?? 0, usedBy: usage.get(meta.id) ?? [] });
    }
    return summaries.sort((a, b) => a.name.localeCompare(b.name));
  }

  /** Where a file of a machine is, under the storage's root (for a worker that opens the file itself). */
  vmFilePath(id: string, name: string): string[] {
    return [VMS, id, name];
  }

  /** A file of a machine (its UEFI variables), if it has one. */
  /** Remove a machine's file, if it has it. */
  async removeVmFile(id: string, name: string): Promise<void> {
    const directory = await (await this.vmsDirectory()).directory(id);
    try {
      await directory?.remove(name);
    } catch {
      // (not there)
    }
  }

  async readVmFile(id: string, name: string): Promise<Blob | undefined> {
    const directory = await (await this.vmsDirectory()).directory(id);
    return directory?.read(name);
  }

  /** Write a file of the machine's (a stream is written as it comes). */
  async writeVmFile(id: string, name: string, data: Uint8Array | ReadableStream<Uint8Array>): Promise<void> {
    const directory = await (await this.vmsDirectory()).directory(id);
    if (directory === undefined) throw new StoreError(`There is no machine ${id}.`);
    await directory.write(name, data instanceof Uint8Array ? new Blob([data as BlobPart]) : data);
  }

  /** Where a remote image says which of its pieces it holds (`remote.ts`). */
  imageFetchedPath(id: string): string[] {
    return [IMAGES, id, FETCHED];
  }

  /**
   * An image that is a copy of the file at `url`, filled as machines read it (`remoteHandle`): nothing is fetched now.
   * The server must send parts of the file (HTTP ranges), and let this page read it (CORS).
   */
  async addRemoteImage(kind: ImageKind, url: string, name = fileNameOf(url)): Promise<ImageMeta> {
    const probe = await fetch(url, { headers: { Range: "bytes=0-1" } });
    const total = Number(/\/(\d+)$/.exec(probe.headers.get("content-range") ?? "")?.[1]);
    await probe.body?.cancel();
    if (probe.status !== 206 || !Number.isFinite(total)) {
      throw new StoreError(`${url} is not sent in parts (HTTP ranges): it is fetched whole instead.`);
    }
    return this.addImage(
      kind,
      name,
      { type: "url", url },
      async ({ directory, file }) => {
        await directory.write(file, "");
        await directory.write(FETCHED, "");
        return total;
      },
      undefined,
      { url, size: total },
    );
  }

  /** Where an image's bytes are, under the storage's root (for a worker that opens the file itself). */
  imageDataPath(id: string): string[] {
    return [IMAGES, id, DATA];
  }

  /**
   * A new image whose bytes `fill` writes (into `directory`'s file `data`, or at `path` from a worker); it returns the
   * image's size. The image is listed only once it is complete.
   */
  async addImage(
    kind: ImageKind,
    name: string,
    source: ImageSource,
    fill: (target: { path: string[]; directory: StoreDirectory; file: string }) => Promise<number>,
    below?: string,
    remote?: { url: string; size: number },
  ): Promise<ImageMeta> {
    const id = crypto.randomUUID();
    const images = await this.imagesDirectory();
    const directory = (await images.directory(id, { create: true }))!;
    try {
      const sizeBytes = await fill({ path: this.imageDataPath(id), directory, file: DATA });
      const meta: ImageMeta = {
        id,
        kind,
        name,
        sizeBytes,
        source,
        createdAt: now(),
        ...(below ? { below } : {}),
        ...(remote ? { remote } : {}),
      };
      // meta.json is written last: an image that stops halfway leaves nothing behind in listImages.
      await writeJson(directory, META, meta);
      return meta;
    } catch (error) {
      await images.remove(id);
      throw error;
    }
  }

  /**
   * Copy an ISO, a boot file or a cloud image into the store, from a file the user picked or from a URL. `onProgress` hears the bytes
   * copied so far and the total when it is known. A URL must allow this page to read it (CORS) until the relay
   * exists. (Disks are imported by `importDisk`, which converts them.)
   */
  async importImage(
    kind: PlainImageKind,
    source: ImportSource,
    onProgress?: (bytes: number, total: number | undefined) => void,
  ): Promise<ImageMeta> {
    let stream: ReadableStream<Uint8Array>;
    let total: number | undefined;
    let name: string;
    let origin: ImageSource;
    if ("file" in source) {
      stream = source.file.stream();
      total = source.file.size;
      name = source.file.name;
      origin = { type: "file", fileName: source.file.name };
    } else {
      const response = await fetch(source.url);
      if (!response.ok || response.body === null) {
        throw new StoreError(`Could not download ${source.url}: ${response.status} ${response.statusText}`);
      }
      stream = response.body;
      const length = Number(response.headers.get("content-length"));
      total = Number.isFinite(length) && length > 0 ? length : undefined;
      name = source.name ?? fileNameOf(source.url);
      origin = { type: "url", url: source.url };
    }

    return this.addImage(kind, name, origin, ({ directory, file }) =>
      directory.write(file, stream, (bytes) => onProgress?.(bytes, total)),
    );
  }

  /** Record a disk's new size (after it was grown). */
  async setImageSize(id: string, sizeBytes: number): Promise<void> {
    const directory = await (await this.imagesDirectory()).directory(id);
    const meta = directory === undefined ? undefined : await readJson<ImageMeta>(directory, META);
    if (directory === undefined || meta === undefined) throw new StoreError(`There is no image ${id}.`);
    await writeJson(directory, META, { ...meta, sizeBytes });
  }

  async readImage(id: string): Promise<Blob | undefined> {
    const directory = await (await this.imagesDirectory()).directory(id);
    return directory?.read(DATA);
  }

  async deleteImage(id: string): Promise<void> {
    const image = (await this.listImages()).find((summary) => summary.id === id);
    if (image === undefined) return;
    if (image.usedBy.length > 0) throw new StoreError(`"${image.name}" is attached to a machine.`);
    const over = (await this.listImages()).find((other) => other.below === id);
    if (over !== undefined) throw new StoreError(`"${over.name}" is over "${image.name}".`);
    await (await this.imagesDirectory()).remove(id);
  }

  /** The network a new machine is plugged into: the first one, made ("Default") when there is none; it reaches the
   *  internet when this browser has a relay (the public site's, by default). */
  async ensureDefaultNetwork(): Promise<NetworkConfig> {
    const networks = await this.listNetworkConfigs();
    if (networks.length > 0) return networks[0];
    const config = {
      ...newNetworkConfig(crypto.randomUUID(), DEFAULT_NETWORK_NAME, []),
      internet: readRelaySettings() !== null,
    };
    await this.createNetwork(config);
    return config;
  }

  private async listNetworkConfigs(): Promise<NetworkConfig[]> {
    const networks = await this.networksDirectory();
    const configs: NetworkConfig[] = [];
    for (const entry of await networks.list()) {
      if (entry.kind !== "directory") continue;
      const config = await readJson<NetworkConfig>((await networks.directory(entry.name))!, CONFIG);
      if (config !== undefined) configs.push(config);
    }
    return configs.sort((a, b) => a.name.localeCompare(b.name));
  }

  /** The networks, with the machines plugged into each. Makes the default network when there is none. */
  async listNetworks(): Promise<NetworkSummary[]> {
    await this.ensureDefaultNetwork();
    const vms = await this.readVmConfigs();
    return (await this.listNetworkConfigs()).map((config) => ({
      config,
      usedBy: vms.filter((vm) => vm.config.nics.some((nic) => nic.network === config.id)).map((vm) => vm.config.id),
    }));
  }

  private async checkNetworkName(config: NetworkConfig): Promise<void> {
    const name = config.name.trim().toLowerCase();
    const others = (await this.listNetworkConfigs()).filter((other) => other.id !== config.id);
    if (others.some((other) => other.name.trim().toLowerCase() === name)) {
      throw new StoreError(`Another network is already called "${config.name}".`);
    }
  }

  async createNetwork(config: NetworkConfig): Promise<void> {
    const version: number = config.version;
    if (version !== NETWORK_CONFIG_VERSION) throw new StoreError(`Unknown network version ${version}.`);
    await this.checkNetworkName(config);
    const networks = await this.networksDirectory();
    if ((await networks.directory(config.id)) !== undefined) {
      throw new StoreError(`A network with id ${config.id} exists.`);
    }
    await writeJson((await networks.directory(config.id, { create: true }))!, CONFIG, config);
  }

  /** The addresses a network's services lent (the module's own form), kept for when no tab serves it. */
  async readNetworkLeases(id: string): Promise<Uint8Array> {
    const directory = await (await this.networksDirectory()).directory(id);
    const blob = await directory?.read(LEASES);
    return blob === undefined ? new Uint8Array() : new Uint8Array(await blob.arrayBuffer());
  }

  async writeNetworkLeases(id: string, leases: Uint8Array): Promise<void> {
    const directory = await (await this.networksDirectory()).directory(id);
    // (a network deleted meanwhile: nothing to keep)
    if (directory !== undefined) await directory.write(LEASES, new Blob([leases as BlobPart]));
  }

  async updateNetwork(config: NetworkConfig): Promise<void> {
    await this.checkNetworkName(config);
    const directory = await (await this.networksDirectory()).directory(config.id);
    if (directory === undefined) throw new StoreError(`No network with id ${config.id}.`);
    await writeJson(directory, CONFIG, config);
  }

  /** Remove a network. Refused while a machine has a card plugged into it. */
  async deleteNetwork(id: string): Promise<void> {
    const network = (await this.listNetworks()).find((summary) => summary.config.id === id);
    if (network === undefined) return;
    if (network.usedBy.length > 0) throw new StoreError(`Machines are plugged into "${network.config.name}".`);
    await (await this.networksDirectory()).remove(id);
  }
}
