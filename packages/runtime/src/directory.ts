// Where the store keeps its files: a small directory interface with one implementation over the browser's
// origin-private file system (OPFS) and one in memory (for tests and for browsers without OPFS).

export interface DirectoryEntry {
  name: string;
  kind: "file" | "directory";
}

export interface StoreDirectory {
  /** A subdirectory; `undefined` when it does not exist and `create` is not set. */
  directory(name: string, options?: { create?: boolean }): Promise<StoreDirectory | undefined>;
  list(): Promise<DirectoryEntry[]>;
  /** The contents of a file; `undefined` when there is no such file. */
  read(name: string): Promise<Blob | undefined>;
  /**
   * Replace a file's contents. A stream is written as it arrives, and `onProgress` hears the bytes written so far.
   * Returns the number of bytes written.
   */
  write(
    name: string,
    data: Blob | string | ReadableStream<Uint8Array>,
    onProgress?: (bytes: number) => void,
  ): Promise<number>;
  /** Remove a file, or a directory with everything in it. Removing what does not exist is not an error. */
  remove(name: string): Promise<void>;
}

/** Counts the bytes that pass through it. */
function countingStream(onProgress: (bytes: number) => void): TransformStream<Uint8Array, Uint8Array> {
  let written = 0;
  return new TransformStream({
    transform(chunk, controller) {
      written += chunk.byteLength;
      onProgress(written);
      controller.enqueue(chunk);
    },
  });
}

function toStream(data: Blob | string | ReadableStream<Uint8Array>): ReadableStream<Uint8Array> {
  if (typeof data === "string") return new Blob([data]).stream();
  if (data instanceof Blob) return data.stream();
  return data;
}

export function opfsDirectory(handle: FileSystemDirectoryHandle): StoreDirectory {
  return {
    async directory(name, options) {
      try {
        return opfsDirectory(await handle.getDirectoryHandle(name, { create: options?.create ?? false }));
      } catch (error) {
        if (error instanceof DOMException && error.name === "NotFoundError") return undefined;
        throw error;
      }
    },
    async list() {
      const entries: DirectoryEntry[] = [];
      for await (const [name, entry] of handle.entries()) entries.push({ name, kind: entry.kind });
      return entries;
    },
    async read(name) {
      try {
        return await (await handle.getFileHandle(name)).getFile();
      } catch (error) {
        if (error instanceof DOMException && error.name === "NotFoundError") return undefined;
        throw error;
      }
    },
    async write(name, data, onProgress) {
      const file = await handle.getFileHandle(name, { create: true });
      const writable = await file.createWritable();
      let written = 0;
      const counter = countingStream((bytes) => {
        written = bytes;
        onProgress?.(bytes);
      });
      // pipeTo closes the writable when the source ends, which commits the new contents.
      await toStream(data).pipeThrough(counter).pipeTo(writable);
      return written;
    },
    async remove(name) {
      try {
        await handle.removeEntry(name, { recursive: true });
      } catch (error) {
        if (error instanceof DOMException && error.name === "NotFoundError") return;
        throw error;
      }
    },
  };
}

/** The OPFS root of this origin. */
export async function openOpfsRoot(): Promise<StoreDirectory> {
  return opfsDirectory(await navigator.storage.getDirectory());
}

interface MemoryNode {
  files: Map<string, Blob>;
  directories: Map<string, MemoryNode>;
}

export function memoryDirectory(): StoreDirectory {
  return memoryNodeDirectory({ files: new Map(), directories: new Map() });
}

function memoryNodeDirectory(node: MemoryNode): StoreDirectory {
  return {
    async directory(name, options) {
      let child = node.directories.get(name);
      if (child === undefined && options?.create) {
        child = { files: new Map(), directories: new Map() };
        node.directories.set(name, child);
      }
      return child === undefined ? undefined : memoryNodeDirectory(child);
    },
    async list() {
      return [
        ...[...node.directories.keys()].map((name) => ({ name, kind: "directory" as const })),
        ...[...node.files.keys()].map((name) => ({ name, kind: "file" as const })),
      ];
    },
    async read(name) {
      return node.files.get(name);
    },
    async write(name, data, onProgress) {
      const chunks: Uint8Array<ArrayBuffer>[] = [];
      const counter = countingStream((bytes) => onProgress?.(bytes));
      await toStream(data)
        .pipeThrough(counter)
        // A copy: the chunk may be a view on memory the source reuses (or on shared memory, which a Blob refuses).
        .pipeTo(new WritableStream({ write: (chunk) => void chunks.push(new Uint8Array(chunk)) }));
      const blob = new Blob(chunks);
      node.files.set(name, blob);
      return blob.size;
    },
    async remove(name) {
      node.files.delete(name);
      node.directories.delete(name);
    },
  };
}
