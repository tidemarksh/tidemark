// Files a machine's thread reads and writes whole, by offset: in Node.js, of the file system; in a browser, of the
// origin's private file system (OPFS), through a synchronous access handle (a thread of the page's, which may block).
// For the machine's saved state (Suspend: its memory and its devices', cpu.ts).

export interface File {
  size(): number;
  /** `into.length` bytes at `offset` (false: they could not all be read) */
  read(offset: number, into: Uint8Array): boolean;
  write(offset: number, from: Uint8Array): boolean;
  truncate(size: number): void;
  close(): void;
}

/** Node.js has a process; a browser's worker does not. */
const inNode =
  typeof (globalThis as { process?: { versions?: { node?: string } } }).process?.versions?.node === "string";

/** The file at `path` ("a/b/c": in OPFS, directories from its root), made if `create` (with its directories). */
export async function openFile(path: string, create = false): Promise<File> {
  return inNode ? openNode(path, create) : openOpfs(path, create);
}

// (Node.js's file system, as far as this needs it: the page's build has no Node.js types)
interface NodeFs {
  openSync(path: string, flags: string): number;
  closeSync(fd: number): void;
  fstatSync(fd: number): { size: number };
  readSync(fd: number, into: Uint8Array, at: number, len: number, position: number): number;
  writeSync(fd: number, from: Uint8Array, at: number, len: number, position: number): number;
  ftruncateSync(fd: number, size: number): void;
  fsyncSync(fd: number): void;
}

async function openNode(path: string, create: boolean): Promise<File> {
  // (a name the browser's build does not take for a module of its own)
  const fs = (await import(/* @vite-ignore */ `node:${"fs"}`)) as NodeFs;
  const fd = fs.openSync(path, create ? "w+" : "r");
  return {
    size: () => fs.fstatSync(fd).size,
    read: (offset, into) => {
      let done = 0;
      while (done < into.length) {
        const n = fs.readSync(fd, into, done, into.length - done, offset + done);
        if (n <= 0) return false;
        done += n;
      }
      return true;
    },
    write: (offset, from) => {
      let done = 0;
      while (done < from.length) done += fs.writeSync(fd, from, done, from.length - done, offset + done);
      return true;
    },
    truncate: (size) => fs.ftruncateSync(fd, size),
    close: () => {
      fs.fsyncSync(fd);
      fs.closeSync(fd);
    },
  };
}

interface SyncHandle {
  getSize(): number;
  read(into: Uint8Array, options: { at: number }): number;
  write(from: Uint8Array, options: { at: number }): number;
  truncate(size: number): void;
  flush(): void;
  close(): void;
}

async function openOpfs(path: string, create: boolean): Promise<File> {
  let dir = await navigator.storage.getDirectory();
  const parts = path.split("/").filter((p) => p !== "");
  for (const p of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(p, { create });
  const handle = await dir.getFileHandle(parts[parts.length - 1], { create });
  const h = (await (
    handle as unknown as { createSyncAccessHandle(): Promise<SyncHandle> }
  ).createSyncAccessHandle()) as SyncHandle;
  // (a handle does not take a view of shared memory: the bytes go through a buffer of its own)
  let buffer = new Uint8Array(1 << 20);
  const room = (n: number) => {
    if (buffer.length < n) buffer = new Uint8Array(n);
    return buffer.subarray(0, n);
  };
  return {
    size: () => h.getSize(),
    read: (offset, into) => {
      const b = room(into.length);
      if (h.read(b, { at: offset }) !== into.length) return false;
      into.set(b);
      return true;
    },
    write: (offset, from) => {
      const b = room(from.length);
      b.set(from);
      return h.write(b, { at: offset }) === from.length;
    },
    truncate: (size) => h.truncate(size),
    close: () => {
      h.flush();
      h.close();
    },
  };
}

/** The pieces of a saved machine's state file: its header (JSON) and the devices' state. */
export interface SavedState {
  version: 2;
  /** the machine's clock when it was saved (ns), its CPUs and its memory's size */
  clock: string;
  cpus: number;
  bytes: number;
  /** the memory file holds the memory's pieces of `PIECE` bytes that are not zeros, one after another: their
   *  numbers (the rest are zeros) */
  pieces: number[];
}

/** The size of a piece of saved memory. */
export const PIECE = 1 << 20;

/** The state file: the header's length (32-bit little-endian), the header, the devices' state. */
export function packState(header: SavedState, devices: Uint8Array): Uint8Array {
  const h = new TextEncoder().encode(JSON.stringify(header));
  const out = new Uint8Array(4 + h.length + devices.length);
  new DataView(out.buffer).setUint32(0, h.length, true);
  out.set(h, 4);
  out.set(devices, 4 + h.length);
  return out;
}

export function unpackState(bytes: Uint8Array): { header: SavedState; devices: Uint8Array } {
  const n = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0, true);
  const header = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + n))) as SavedState;
  if (header.version !== 2) throw new Error(`a saved state of version ${String(header.version)}`);
  return { header, devices: bytes.subarray(4 + n) };
}
