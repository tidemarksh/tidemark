// Files of the browser's storage (OPFS) for the VM's wasm module: the `host_storage_*` imports over the files a
// thread opened. A file is opened with a synchronous access handle, which only a worker can have, and which a
// browser may let only one thread hold for a file (Firefox does): the thread that opens it is the one that uses it.

/** The part of a synchronous access handle that is used (not in the DOM types, which describe the page). */
export interface SyncAccessHandle {
  read(buffer: ArrayBufferView, options?: { at?: number }): number;
  write(buffer: ArrayBufferView, options?: { at?: number }): number;
  getSize(): number;
  truncate(size: number): void;
  flush(): void;
  close(): void;
}

/** Open the file at `path` (directory names, then the file's) under the storage's root, creating it if asked. */
export async function openSyncHandle(path: string[], options?: { create?: boolean }): Promise<SyncAccessHandle> {
  let directory = await navigator.storage.getDirectory();
  for (const name of path.slice(0, -1)) directory = await directory.getDirectoryHandle(name);
  const file = await directory.getFileHandle(path.at(-1)!, { create: options?.create ?? false });
  return (file as unknown as { createSyncAccessHandle(): Promise<SyncAccessHandle> }).createSyncAccessHandle();
}

/**
 * The storage imports: storage `k` is `files[k]`. `bytes` views the module's memory; `onError` hears why the browser
 * refused (the module only learns that it did).
 */
export function storageImports(
  files: SyncAccessHandle[],
  bytes: (ptr: number, len: number) => Uint8Array,
  onError: (error: unknown) => void,
) {
  const whole = (k: number, did: string, done: number, len: number, offset: number): boolean => {
    if (done === len) return true;
    onError(new Error(`${did} ${done} of ${len} bytes at ${offset} (the file has ${files[k]?.getSize()} bytes)`));
    return false;
  };
  const attempt = (work: () => boolean): number => {
    try {
      return work() ? 1 : 0;
    } catch (error) {
      onError(error);
      return 0;
    }
  };
  return {
    host_storage_size: (k: number) => {
      try {
        return files[k].getSize();
      } catch (error) {
        onError(error);
        return -1;
      }
    },
    // (the handle reads into and writes from the shared memory directly)
    host_storage_read: (k: number, offset: number, ptr: number, len: number) =>
      attempt(() => whole(k, "read", files[k].read(bytes(ptr, len), { at: offset }), len, offset)),
    host_storage_write: (k: number, offset: number, ptr: number, len: number) =>
      attempt(() => whole(k, "wrote", files[k].write(bytes(ptr, len), { at: offset }), len, offset)),
    host_storage_set_size: (k: number, size: number) =>
      attempt(() => {
        files[k].truncate(size);
        return true;
      }),
    host_storage_flush: (k: number) =>
      attempt(() => {
        files[k].flush();
        return true;
      }),
  };
}

/** Imports of the module that a thread does not provide: they fail loudly if they are ever called. */
export function missingImports(
  module: WebAssembly.Module,
  provided: Record<string, unknown>,
  where: string,
  of = "host",
) {
  const missing: Record<string, () => never> = {};
  for (const { module: from, name, kind } of WebAssembly.Module.imports(module)) {
    if (from === of && kind === "function" && !(name in provided)) {
      missing[name] = () => {
        throw new Error(`${name} is not available ${where}`);
      };
    }
  }
  return missing;
}
