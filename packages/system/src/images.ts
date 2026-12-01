// Disk images: a new disk, a disk over another, a disk from a raw or qcow2 image, a disk grown, a disk read out as a raw
// image, a password's hash. Disks are in the qcow2 format; the work is done by the VM's own wasm module in a thread
// of its own (one implementation of the format). Two layers: the tools work on files at places (`FileAt`: OPFS or the
// file system), and the browser's storage of images (`VmStore`) keeps what they made under ids and names.

import { type FileAt, type ImageMeta, type ImageSource, type VmStore, opfs } from "@tidemarksh/machine";
import type { ImageReply, ImageRequest } from "./image-worker.ts";

type Request = ImageRequest extends infer R ? (R extends { id: number } ? Omit<R, "id"> : never) : never;

/** The VM's module the tools run (compiled, or where it is served), and their thread (a Web Worker by default). */
export type Tools = string | { wasm: WebAssembly.Module | string; thread?: () => Worker };

/** The image tools' worker, for one task. */
class ImageTools {
  private readonly worker: Worker;
  private next = 0;
  private readonly waiting = new Map<
    number,
    {
      resolve: (value: unknown) => void;
      reject: (error: Error) => void;
      onProgress?: (bytes: number, total?: number) => void;
    }
  >();

  private constructor(thread?: () => Worker) {
    this.worker = thread?.() ?? new Worker(new URL("./image-worker.ts", import.meta.url), { type: "module" });
    this.worker.onmessage = (event: MessageEvent<ImageReply>) => {
      const reply = event.data;
      const waiter = this.waiting.get(reply.id);
      if (waiter === undefined) return;
      if ("progress" in reply) {
        waiter.onProgress?.(reply.progress, reply.total);
        return;
      }
      this.waiting.delete(reply.id);
      if (reply.ok) waiter.resolve(reply.value);
      else waiter.reject(new Error(reply.error));
    };
    this.worker.onerror = (event) => {
      for (const waiter of this.waiting.values()) waiter.reject(new Error(event.message));
      this.waiting.clear();
    };
  }

  static async start(source: Tools): Promise<ImageTools> {
    const tools = new ImageTools(typeof source === "string" ? undefined : source.thread);
    try {
      await tools.ask({ op: "load", wasm: typeof source === "string" ? source : source.wasm });
    } catch (error) {
      tools.stop();
      throw error;
    }
    return tools;
  }

  ask<T>(request: Request, onProgress?: (bytes: number, total?: number) => void): Promise<T> {
    const id = this.next++;
    return new Promise<T>((resolve, reject) => {
      this.waiting.set(id, { resolve: resolve as (value: unknown) => void, reject, onProgress });
      this.worker.postMessage({ ...request, id } as ImageRequest);
    });
  }

  stop(): void {
    this.worker.terminate();
  }
}

async function withTools<T>(source: Tools, work: (tools: ImageTools) => Promise<T>): Promise<T> {
  const tools = await ImageTools.start(source);
  try {
    return await work(tools);
  } finally {
    tools.stop();
  }
}

// ---- The tools, on files at places

/** A new, empty disk of `sizeBytes` capacity at `at`. It takes room only as the guest writes to it. */
export function makeDisk(tools: Tools, at: FileAt, sizeBytes: number): Promise<void> {
  return withTools(tools, (t) => t.ask({ op: "create", at, size: sizeBytes }));
}

/** A new disk at `at` over the image the disks name `below` (its qcow2 backing file), as large as it: it reads as that
 *  one, holds only what is written to it, and `below` is not written. It takes no time and little room. */
export function makeDiskOver(tools: Tools, at: FileAt, sizeBytes: number, below: string): Promise<void> {
  return withTools(tools, (t) => t.ask({ op: "over", at, size: sizeBytes, below }));
}

/**
 * A disk at `at` from a raw or qcow2 image (a file the user picked, or one at a place), written anew: what is all zeros
 * takes no room, compressed clusters are expanded. With `growTo`, a disk smaller than that is then grown to it.
 * Returns the disk's size. `onProgress` hears how far it is, of a total.
 */
export function importImage(
  tools: Tools,
  from: Blob | FileAt,
  at: FileAt,
  options: { growTo?: number; onProgress?: (done: number, total: number) => void } = {},
): Promise<number> {
  const total = from instanceof Blob ? from.size : 0;
  return withTools(tools, async (t) => {
    const size = await t.ask<number>({ op: "import", at, from }, (done, of) => options.onProgress?.(done, of ?? total));
    if (options.growTo === undefined || options.growTo <= size) return size;
    await t.ask({ op: "grow", at, size: options.growTo });
    return options.growTo;
  });
}

/** Make the disk at `at` `sizeBytes` large (never smaller). It fails while a machine runs on the disk. */
export function growImage(tools: Tools, at: FileAt, sizeBytes: number): Promise<void> {
  return withTools(tools, (t) => t.ask({ op: "grow", at, size: sizeBytes }));
}

/** Where a raw image is written: a file the user chose to save, written in place (what is all zeros is skipped). */
export interface RawTarget {
  write(data: ArrayBuffer, position: number): Promise<void>;
  /** the file's final size (the skipped zeros at its end included) */
  finish(size: number): Promise<void>;
}

/**
 * Write the disk at `at` as a raw image to `target` (the images it is over read where it holds nothing). It fails while
 * a machine runs on the disk (the machine holds its file). `onProgress` hears the bytes done so far, and the size.
 */
export function readImageRaw(
  tools: Tools,
  at: FileAt,
  below: { file: FileAt; name: string }[],
  target: RawTarget,
  onProgress?: (bytes: number, total: number) => void,
): Promise<void> {
  return withTools(tools, async (t) => {
    const size = await t.ask<number>({ op: "open", at, below });
    const piece = 4 << 20;
    for (let offset = 0; offset < size; offset += piece) {
      const length = Math.min(piece, size - offset);
      const data = await t.ask<ArrayBuffer | null>({ op: "read", offset, length });
      if (data !== null) await target.write(data, offset);
      onProgress?.(offset + length, size);
    }
    await t.ask({ op: "close" });
    await target.finish(size);
  });
}

/**
 * The SHA-512 crypt hash of a password (what cloud-init is given), with a random
 * salt. The password itself is not kept.
 */
export function hashPassword(tools: Tools, password: string): Promise<string> {
  return withTools(tools, (t) =>
    t.ask<string>({ op: "hash", password, salt: crypto.getRandomValues(new Uint8Array(12)) }),
  );
}

// ---- The browser's storage of images: what the tools made, kept under ids and names

/** An image's file in the storage. */
function placeOf(store: VmStore, id: string): FileAt {
  return opfs(store.imageDataPath(id).join("/"));
}

/** A new, empty disk of `sizeBytes` capacity. It takes room only as the guest writes to it. */
export function createDisk(store: VmStore, tools: Tools, name: string, sizeBytes: number): Promise<ImageMeta> {
  return store.addImage("disk", name, { type: "new" }, async ({ path }) => {
    await makeDisk(tools, opfs(path.join("/")), sizeBytes);
    return sizeBytes;
  });
}

/**
 * A disk from a raw or qcow2 image the user picked, written anew in the format kept here: what is all zeros takes no
 * room, compressed clusters are expanded. With `growTo`, a disk smaller than that is
 * then grown to it (a cloud image, to the machine's disk size). `onProgress` hears how far it is, of a total.
 */
export function importDisk(
  store: VmStore,
  tools: Tools,
  file: File,
  onProgress?: (done: number, total: number) => void,
  options: { name?: string; growTo?: number; source?: ImageSource } = {},
): Promise<ImageMeta> {
  const name = options.name ?? file.name;
  return store.addImage("disk", name, options.source ?? { type: "file", fileName: file.name }, ({ path }) =>
    importImage(tools, file, opfs(path.join("/")), { growTo: options.growTo, onProgress }),
  );
}

/** The size of the disk a qcow2 image holds (its header says), or undefined: not a qcow2 image. */
async function qcow2Size(data: Blob): Promise<number | undefined> {
  const head = new DataView(await data.slice(0, 32).arrayBuffer());
  if (head.byteLength < 32 || head.getUint32(0) !== 0x514649fb) return undefined;
  return Number(head.getBigUint64(24));
}

/** A disk others are over: its image's id, and its size as a disk. */
export interface Base {
  id: string;
  sizeBytes: number;
}

/**
 * What machines' disks made from a kept cloud image (`kind` "cloud") are over (`diskFromImage`): a qcow2 image as it
 * came (compressed or not: it is read, never written); another (raw) written anew as a disk, once, and kept.
 */
export async function baseOfImage(
  store: VmStore,
  tools: Tools,
  imageId: string,
  onProgress?: (done: number, total: number) => void,
): Promise<Base> {
  const images = await store.listImages();
  const image = images.find((i) => i.id === imageId);
  const data = await store.readImage(imageId);
  if (image === undefined || data === undefined) throw new Error("The cloud image is no longer in the storage.");
  const size = await qcow2Size(data);
  if (size !== undefined) return { id: imageId, sizeBytes: size };
  const made = images.find((i) => i.source.type === "image" && i.source.id === imageId);
  if (made !== undefined) return made;
  const file = data instanceof File ? data : new File([data], image.name);
  return importDisk(store, tools, file, onProgress, {
    name: `${image.name} as a disk`,
    source: { type: "image", id: imageId },
  });
}

/**
 * A machine's disk made from a kept cloud image: a disk over the image's base (`baseOfImage`), grown to `growTo`. The
 * kept image and its base stay as they are, for the next machine.
 */
export async function diskFromImage(
  store: VmStore,
  tools: Tools,
  imageId: string,
  name: string,
  growTo: number,
  onProgress?: (done: number, total: number) => void,
): Promise<ImageMeta> {
  const base = await baseOfImage(store, tools, imageId, onProgress);
  const disk = await diskOver(store, tools, base, name);
  if (growTo <= disk.sizeBytes) return disk;
  await growDisk(store, tools, disk.id, growTo);
  return { ...disk, sizeBytes: growTo };
}

/** A new disk over `below` (a qcow2 backing file): it reads as that one, holds only what is written to it, and
 *  `below` is not written. It takes no time and little room. */
export async function diskOver(store: VmStore, tools: Tools, below: Base, name: string): Promise<ImageMeta> {
  return store.addImage(
    "disk",
    name,
    { type: "new" },
    async ({ path }) => {
      await makeDiskOver(tools, opfs(path.join("/")), below.sizeBytes, below.id);
      return below.sizeBytes;
    },
    below.id,
  );
}

/** Make a disk `sizeBytes` large (never smaller). It fails while a machine runs on the disk. */
export async function growDisk(store: VmStore, tools: Tools, id: string, sizeBytes: number): Promise<void> {
  await growImage(tools, placeOf(store, id), sizeBytes);
  await store.setImageSize(id, sizeBytes);
}

/**
 * Write a disk as a raw image to `target`. It fails while a machine runs on the disk (the machine holds its file).
 * `onProgress` hears the bytes done so far, and the disk's size.
 */
export async function exportDiskRaw(
  store: VmStore,
  tools: Tools,
  id: string,
  target: RawTarget,
  onProgress?: (bytes: number, total: number) => void,
): Promise<void> {
  // (a disk over others: they are read where it holds nothing)
  const images = await store.listImages();
  const below: { file: FileAt; name: string }[] = [];
  for (let at = images.find((i) => i.id === id)?.below; at !== undefined;) {
    below.push({ file: placeOf(store, at), name: at });
    at = images.find((i) => i.id === at)?.below;
  }
  return readImageRaw(tools, placeOf(store, id), below, target, onProgress);
}
