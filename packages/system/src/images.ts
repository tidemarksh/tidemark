// Disk images: a new disk, a disk over another, a disk from a raw or qcow2 image, a disk grown, a disk read out as a raw
// image, a password's hash, on files at places (`FileAt`: OPFS or the file system). Disks are in the qcow2 format; the
// work is done by the VM's own wasm module in a thread of its own (one implementation of the format).

import type { FileAt } from "@tidemarksh/machine";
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
