// Disk images, as the user makes and moves them: a new disk, a disk imported from a raw or qcow2 file, a disk exported
// as a raw file. Disks are kept in the qcow2 format; the work is done by the VM's own wasm module
// in a worker (one implementation of the format), on the image's file in the browser's storage.

import type { ImageMeta, ImageSource, VmStore } from "@tidemarksh/machine";
import type { ImageReply, ImageRequest } from "./image-worker.ts";

type Request = ImageRequest extends infer R ? (R extends { id: number } ? Omit<R, "id"> : never) : never;

/** The image tools' worker, for one task. */
class ImageTools {
  private readonly worker = new Worker(new URL("./image-worker.ts", import.meta.url), { type: "module" });
  private next = 0;
  private readonly waiting = new Map<
    number,
    {
      resolve: (value: unknown) => void;
      reject: (error: Error) => void;
      onProgress?: (bytes: number, total?: number) => void;
    }
  >();

  private constructor() {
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

  static async start(wasmUrl: string): Promise<ImageTools> {
    const tools = new ImageTools();
    try {
      await tools.ask({ op: "load", wasmUrl });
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

async function withTools<T>(wasmUrl: string, work: (tools: ImageTools) => Promise<T>): Promise<T> {
  const tools = await ImageTools.start(wasmUrl);
  try {
    return await work(tools);
  } finally {
    tools.stop();
  }
}

/** A new, empty disk of `sizeBytes` capacity. It takes room only as the guest writes to it. */
export function createDisk(store: VmStore, wasmUrl: string, name: string, sizeBytes: number): Promise<ImageMeta> {
  return store.addImage("disk", name, { type: "new" }, ({ path }) =>
    withTools(wasmUrl, async (tools) => {
      await tools.ask({ op: "create", path, size: sizeBytes });
      return sizeBytes;
    }),
  );
}

/**
 * A disk from a raw or qcow2 image the user picked, written anew in the format kept here: what is all zeros takes no
 * room, compressed clusters are expanded. With `growTo`, a disk smaller than that is
 * then grown to it (a cloud image, to the machine's disk size). `onProgress` hears how far it is, of a total.
 */
export function importDisk(
  store: VmStore,
  wasmUrl: string,
  file: File,
  onProgress?: (done: number, total: number) => void,
  options: { name?: string; growTo?: number; source?: ImageSource } = {},
): Promise<ImageMeta> {
  const name = options.name ?? file.name;
  return store.addImage("disk", name, options.source ?? { type: "file", fileName: file.name }, ({ path }) =>
    withTools(wasmUrl, async (tools) => {
      const size = await tools.ask<number>({ op: "import", path, file }, (done, total) =>
        onProgress?.(done, total ?? file.size),
      );
      if (options.growTo === undefined || options.growTo <= size) return size;
      await tools.ask({ op: "grow", path, size: options.growTo });
      return options.growTo;
    }),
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
  wasmUrl: string,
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
  return importDisk(store, wasmUrl, file, onProgress, {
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
  wasmUrl: string,
  imageId: string,
  name: string,
  growTo: number,
  onProgress?: (done: number, total: number) => void,
): Promise<ImageMeta> {
  const base = await baseOfImage(store, wasmUrl, imageId, onProgress);
  const disk = await diskOver(store, wasmUrl, base, name);
  if (growTo <= disk.sizeBytes) return disk;
  await growDisk(store, wasmUrl, disk.id, growTo);
  return { ...disk, sizeBytes: growTo };
}

/**
 * The SHA-512 crypt hash of a password (what cloud-init is given), with a random
 * salt. The password itself is not kept.
 */
export function hashPassword(wasmUrl: string, password: string): Promise<string> {
  return withTools(wasmUrl, (tools) =>
    tools.ask<string>({ op: "hash", password, salt: crypto.getRandomValues(new Uint8Array(12)) }),
  );
}

/** A new disk over `below` (a qcow2 backing file): it reads as that one, holds only what is written to it, and
 *  `below` is not written. It takes no time and little room. */
export async function diskOver(store: VmStore, wasmUrl: string, below: Base, name: string): Promise<ImageMeta> {
  return store.addImage(
    "disk",
    name,
    { type: "new" },
    async ({ path }) => {
      await withTools(wasmUrl, (tools) => tools.ask({ op: "over", path, size: below.sizeBytes, below: below.id }));
      return below.sizeBytes;
    },
    below.id,
  );
}

/** Make a disk `sizeBytes` large (never smaller). It fails while a machine runs on the disk. */
export async function growDisk(store: VmStore, wasmUrl: string, id: string, sizeBytes: number): Promise<void> {
  await withTools(wasmUrl, (tools) => tools.ask({ op: "grow", path: store.imageDataPath(id), size: sizeBytes }));
  await store.setImageSize(id, sizeBytes);
}

/** Where a raw export is written: a file the user chose to save, written in place (what is all zeros is skipped). */
export interface RawTarget {
  write(data: ArrayBuffer, position: number): Promise<void>;
  /** the file's final size (the skipped zeros at its end included) */
  finish(size: number): Promise<void>;
}

/**
 * Write a disk as a raw image to `target`. It fails while a machine runs on the disk (the machine holds its file).
 * `onProgress` hears the bytes done so far, and the disk's size.
 */
export function exportDiskRaw(
  store: VmStore,
  wasmUrl: string,
  id: string,
  target: RawTarget,
  onProgress?: (bytes: number, total: number) => void,
): Promise<void> {
  return withTools(wasmUrl, async (tools) => {
    // (a disk over others: they are read where it holds nothing)
    const images = await store.listImages();
    const below: { path: string[]; name: string }[] = [];
    for (let at = images.find((i) => i.id === id)?.below; at !== undefined;) {
      below.push({ path: store.imageDataPath(at), name: at });
      at = images.find((i) => i.id === at)?.below;
    }
    const size = await tools.ask<number>({ op: "open", path: store.imageDataPath(id), below });
    const piece = 4 << 20;
    for (let at = 0; at < size; at += piece) {
      const length = Math.min(piece, size - at);
      const data = await tools.ask<ArrayBuffer | null>({ op: "read", offset: at, length });
      if (data !== null) await target.write(data, at);
      onProgress?.(at + length, size);
    }
    await tools.ask({ op: "close" });
    await target.finish(size);
  });
}
