// Disk images, as the user makes and moves them: a new disk, a disk imported from a raw or qcow2 file, a disk exported
// as a raw file. Disks are kept in the qcow2 format (`design/disk-ja.md`); the work is done by the VM's own wasm module
// in a worker (one implementation of the format), on the image's file in the browser's storage.

import type { ImageMeta, VmStore } from "../store.ts";
import type { ImageReply, ImageRequest } from "./image-worker.ts";

type Request = ImageRequest extends infer R ? (R extends { id: number } ? Omit<R, "id"> : never) : never;

/** The image tools' worker, for one task. */
class ImageTools {
  private readonly worker = new Worker(new URL("./image-worker.ts", import.meta.url), { type: "module" });
  private next = 0;
  private readonly waiting = new Map<
    number,
    { resolve: (value: unknown) => void; reject: (error: Error) => void; onProgress?: (bytes: number) => void }
  >();

  private constructor() {
    this.worker.onmessage = (event: MessageEvent<ImageReply>) => {
      const reply = event.data;
      const waiter = this.waiting.get(reply.id);
      if (waiter === undefined) return;
      if ("progress" in reply) {
        waiter.onProgress?.(reply.progress);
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

  ask<T>(request: Request, onProgress?: (bytes: number) => void): Promise<T> {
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
 * A disk from a raw or qcow2 image the user picked. A raw image is converted (what is all zeros takes no room); a
 * qcow2 image is copied and checked. `onProgress` hears the bytes of the file read so far, and its size.
 */
export function importDisk(
  store: VmStore,
  wasmUrl: string,
  file: File,
  onProgress?: (bytes: number, total: number) => void,
): Promise<ImageMeta> {
  return store.addImage("disk", file.name, { type: "file", fileName: file.name }, ({ path }) =>
    withTools(wasmUrl, (tools) =>
      tools.ask<number>({ op: "import", path, file }, (bytes) => onProgress?.(bytes, file.size)),
    ),
  );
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
    const size = await tools.ask<number>({ op: "open", path: store.imageDataPath(id) });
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
