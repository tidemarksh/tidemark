// The saved machines and images of this browser.
//
// Layout of the store's root directory:
//
//   vms/<id>/config.json     the machine's configuration (VmConfig): the user's choices only
//   vms/<id>/record.json     facts about the machine that are not choices (VmRecord)
//   images/<id>/meta.json    an image's description (ImageMeta)
//   images/<id>/data         an image's bytes
//
// The disk image format is not designed yet, so a new disk is an empty data file plus its capacity in meta.json.

import { type VmConfig, VM_CONFIG_VERSION } from "./config.ts";
import { type StoreDirectory, openOpfsRoot } from "./directory.ts";

export type ImageKind = "iso" | "disk";

export type ImageSource = { type: "file"; fileName: string } | { type: "url"; url: string } | { type: "new" };

export interface ImageMeta {
  id: string;
  kind: ImageKind;
  name: string;
  /** For a disk, its capacity as the guest sees it; for an ISO, the size of the file. */
  sizeBytes: number;
  source: ImageSource;
  createdAt: string;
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
}

export interface VmSummary {
  config: VmConfig;
  record: VmRecord;
  /** Bytes the machine's disks take in the browser's storage. */
  diskUsedBytes: number;
  /** Sum of the capacities of the machine's disks. */
  diskCapacityBytes: number;
}

export type ImportSource = { file: File } | { url: string; name?: string };

/** The store refuses an operation that would leave it inconsistent (a name taken twice, an image still in use). */
export class StoreError extends Error {
  override name = "StoreError";
}

const VMS = "vms";
const IMAGES = "images";
const CONFIG = "config.json";
const RECORD = "record.json";
const META = "meta.json";
const DATA = "data";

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

function fileNameOf(url: string): string {
  try {
    const last = new URL(url).pathname.split("/").filter(Boolean).pop();
    return last === undefined ? url : decodeURIComponent(last);
  } catch {
    return url;
  }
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

  async listVms(): Promise<VmSummary[]> {
    const vms = await this.vmsDirectory();
    const images = new Map((await this.listImages()).map((image) => [image.id, image]));
    const summaries: VmSummary[] = [];
    for (const entry of await vms.list()) {
      if (entry.kind !== "directory") continue;
      const directory = (await vms.directory(entry.name))!;
      const config = await readJson<VmConfig>(directory, CONFIG);
      if (config === undefined) continue;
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

  async createVm(config: VmConfig): Promise<void> {
    // The type says the version is right; a configuration read from an older or newer save may still say otherwise.
    const version: number = config.version;
    if (version !== VM_CONFIG_VERSION) throw new StoreError(`Unknown configuration version ${version}.`);
    await this.checkName(config);
    const vms = await this.vmsDirectory();
    if ((await vms.directory(config.id)) !== undefined) throw new StoreError(`A machine with id ${config.id} exists.`);
    const directory = (await vms.directory(config.id, { create: true }))!;
    await writeJson(directory, CONFIG, config);
    await writeJson(directory, RECORD, { createdAt: now(), lastStartedAt: null } satisfies VmRecord);
  }

  /** Replace a machine's configuration. The caller makes sure the machine is not running. */
  async updateVm(config: VmConfig): Promise<void> {
    await this.checkName(config);
    const directory = await (await this.vmsDirectory()).directory(config.id);
    if (directory === undefined) throw new StoreError(`No machine with id ${config.id}.`);
    await writeJson(directory, CONFIG, config);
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
    for (const entry of await (await this.vmsDirectory()).list()) {
      if (entry.kind !== "directory") continue;
      const config = await readJson<VmConfig>((await (await this.vmsDirectory()).directory(entry.name))!, CONFIG);
      if (config === undefined) continue;
      for (const id of [...config.disks, ...config.cdroms]) {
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

  /** A new, empty disk of `sizeBytes` capacity. It takes space only as the guest writes to it. */
  async createDisk(name: string, sizeBytes: number): Promise<ImageMeta> {
    if (!Number.isSafeInteger(sizeBytes) || sizeBytes <= 0) throw new StoreError("A disk needs a positive size.");
    const meta: ImageMeta = {
      id: crypto.randomUUID(),
      kind: "disk",
      name,
      sizeBytes,
      source: { type: "new" },
      createdAt: now(),
    };
    const directory = (await (await this.imagesDirectory()).directory(meta.id, { create: true }))!;
    await directory.write(DATA, "");
    await writeJson(directory, META, meta);
    return meta;
  }

  /**
   * Copy an ISO or a raw disk image into the store, from a file the user picked or from a URL. `onProgress` hears the
   * bytes copied so far and the total when it is known. A URL must allow this page to read it (CORS) until the relay
   * exists.
   */
  async importImage(
    kind: ImageKind,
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

    const id = crypto.randomUUID();
    const images = await this.imagesDirectory();
    const directory = (await images.directory(id, { create: true }))!;
    try {
      const written = await directory.write(DATA, stream, (bytes) => onProgress?.(bytes, total));
      const meta: ImageMeta = { id, kind, name, sizeBytes: written, source: origin, createdAt: now() };
      // meta.json is written last: an import that stops halfway leaves no image behind in listImages.
      await writeJson(directory, META, meta);
      return meta;
    } catch (error) {
      await images.remove(id);
      throw error;
    }
  }

  async readImage(id: string): Promise<Blob | undefined> {
    const directory = await (await this.imagesDirectory()).directory(id);
    return directory?.read(DATA);
  }

  async deleteImage(id: string): Promise<void> {
    const image = (await this.listImages()).find((summary) => summary.id === id);
    if (image === undefined) return;
    if (image.usedBy.length > 0) throw new StoreError(`"${image.name}" is attached to a machine.`);
    await (await this.imagesDirectory()).remove(id);
  }
}
