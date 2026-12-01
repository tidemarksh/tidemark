// Where a machine's files are, and how a thread opens one: of the origin's private file system (OPFS, in a browser)
// or of the file system (Node.js). A place is plain data, so a thread is given it and opens the file itself; the
// opened file is read and written by offset, synchronously (a thread may block). Every thread opens its files here:
// the disks', the firmware's variables, a saved machine's memory and state, the copies of images at URLs.
//
// A file one thread holds open for writing is not opened by another: OPFS lets one synchronous access handle hold a
// file at a time (across the origin's tabs); in Node.js a lock file next to it does the same, so that two machines
// (two programs) never write one disk.

import type { SyncAccessHandle } from "./storage.ts";

/** A file's place: `path` is "a/b/c" from the OPFS root, or a path of the file system. */
export type FileAt = { kind: "opfs"; path: string } | { kind: "file"; path: string };

export function opfs(path: string): FileAt {
  return { kind: "opfs", path };
}

export function file(path: string): FileAt {
  return { kind: "file", path };
}

export interface OpenOptions {
  /** make the file (and its directories) if it is not there */
  create?: boolean;
  /** only read (an image others may read too: no lock is taken) */
  readOnly?: boolean;
}

/** Another thread or program holds the file open for writing. */
export class FileInUseError extends Error {
  override name = "FileInUseError";
}

/** How long a file held by another handle is waited for (a thread that was just stopped lets go of it). */
const IN_USE_WAIT_MS = 5_000;

/** Open the file at `at` (in a thread that may block). */
export function openFile(at: FileAt, options: OpenOptions = {}): Promise<SyncAccessHandle> {
  return at.kind === "opfs" ? openOpfs(at.path, options) : openNode(at.path, options);
}

async function openOpfs(path: string, options: OpenOptions): Promise<SyncAccessHandle> {
  const create = options.create ?? false;
  let directory = await navigator.storage.getDirectory();
  const parts = path.split("/").filter((p) => p !== "");
  for (const name of parts.slice(0, -1)) directory = await directory.getDirectoryHandle(name, { create });
  const handle = await directory.getFileHandle(parts[parts.length - 1], { create });
  // (the browser lets one handle hold a file, and closes a stopped thread's a moment after it stops: a machine made
  // again in the same page, on the same files, waits for that; another tab's machine holds them for good)
  for (const until = Date.now() + IN_USE_WAIT_MS; ;) {
    try {
      const h = await (
        handle as unknown as { createSyncAccessHandle(): Promise<SyncAccessHandle> }
      ).createSyncAccessHandle();
      return sharedViews(h);
    } catch (error) {
      if (!(error instanceof DOMException && error.name === "NoModificationAllowedError")) throw error;
      if (Date.now() >= until) throw new FileInUseError(`${path} is open in another tab or thread`);
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }
}

/**
 * The handle, reading into and writing from views of shared memory (the machine's) directly where the browser takes
 * them (the file system standard's `AllowSharedBufferSource`; Chromium does), else through a buffer of its own: found
 * out at the first such view, once.
 */
function sharedViews(h: SyncAccessHandle): SyncAccessHandle {
  let direct: boolean | undefined;
  let buffer = new Uint8Array(1 << 20);
  const room = (n: number) => {
    if (buffer.length < n) buffer = new Uint8Array(n);
    return buffer.subarray(0, n);
  };
  const isShared = (v: ArrayBufferView) =>
    typeof SharedArrayBuffer !== "undefined" && v.buffer instanceof SharedArrayBuffer;
  const asBytes = (v: ArrayBufferView) => new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
  const tried = <T>(work: () => T): T | undefined => {
    if (direct === false) return undefined;
    try {
      const r = work();
      direct = true;
      return r;
    } catch (error) {
      if (direct === undefined && error instanceof TypeError) {
        direct = false;
        return undefined;
      }
      throw error;
    }
  };
  return {
    read(view, options) {
      if (!isShared(view)) return h.read(view, options);
      const r = tried(() => h.read(view, options));
      if (r !== undefined) return r;
      const b = room(view.byteLength);
      const n = h.read(b, options);
      asBytes(view).set(b.subarray(0, n));
      return n;
    },
    write(view, options) {
      if (!isShared(view)) return h.write(view, options);
      const r = tried(() => h.write(view, options));
      if (r !== undefined) return r;
      const b = room(view.byteLength);
      b.set(asBytes(view));
      return h.write(b, options);
    },
    getSize: () => h.getSize(),
    truncate: (size) => h.truncate(size),
    flush: () => h.flush(),
    close: () => h.close(),
  };
}

// (Node.js's file system and process, as far as this needs them: the page's build has no Node.js types)
interface NodeFs {
  openSync(path: string, flags: string | number, mode?: number): number;
  closeSync(fd: number): void;
  fstatSync(fd: number): { size: number };
  readSync(fd: number, into: ArrayBufferView, at: number, len: number, position: number): number;
  writeSync(fd: number, from: ArrayBufferView, at: number, len: number, position: number): number;
  ftruncateSync(fd: number, size: number): void;
  fsyncSync(fd: number): void;
  mkdirSync(path: string, options: { recursive: boolean }): void;
  readFileSync(path: string, encoding: "utf8"): string;
  writeSync(fd: number, text: string): number;
  rmSync(path: string, options: { force: boolean }): void;
  constants: { O_RDWR: number; O_CREAT: number };
}

async function openNode(path: string, options: OpenOptions): Promise<SyncAccessHandle> {
  // (a name the browser's build does not take for a module of its own)
  const fs = (await import(/* @vite-ignore */ `node:${"fs"}`)) as NodeFs;
  if (options.create) {
    const dir = path.slice(0, Math.max(0, path.lastIndexOf("/")));
    if (dir !== "") fs.mkdirSync(dir, { recursive: true });
  }
  const unlock = options.readOnly ? () => {} : lock(fs, path);
  let fd: number;
  try {
    fd = fs.openSync(
      path,
      options.readOnly ? "r" : options.create ? fs.constants.O_RDWR | fs.constants.O_CREAT : "r+",
      0o644,
    );
  } catch (error) {
    unlock();
    throw error;
  }
  const bytes = (v: ArrayBufferView) => new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
  return {
    // (the file system reads into and writes from any view, shared memory's too: no copy)
    read(view, o) {
      const into = bytes(view);
      const at = o?.at ?? 0;
      let done = 0;
      while (done < into.length) {
        const n = fs.readSync(fd, into, done, into.length - done, at + done);
        if (n <= 0) break;
        done += n;
      }
      return done;
    },
    write(view, o) {
      const from = bytes(view);
      const at = o?.at ?? 0;
      let done = 0;
      while (done < from.length) done += fs.writeSync(fd, from, done, from.length - done, at + done);
      return done;
    },
    getSize: () => fs.fstatSync(fd).size,
    truncate: (size) => fs.ftruncateSync(fd, size),
    flush: () => fs.fsyncSync(fd),
    close: () => {
      fs.closeSync(fd);
      unlock();
    },
  };
}

/**
 * Let go of the locks this program holds of files at `places`, whose threads ended without closing them (a stopped
 * machine's: its threads are terminated). For the one that started the threads, once they are gone. OPFS lets a
 * terminated thread's handles go itself.
 */
export async function releaseLocks(places: FileAt[]): Promise<void> {
  const paths = places.filter((p) => p.kind === "file").map((p) => p.path);
  if (paths.length === 0) return;
  const fs = (await import(/* @vite-ignore */ `node:${"fs"}`)) as NodeFs;
  const pid = String((globalThis as unknown as { process: { pid: number } }).process.pid);
  for (const path of paths) {
    try {
      if (fs.readFileSync(`${path}.lock`, "utf8") === pid) fs.rmSync(`${path}.lock`, { force: true });
    } catch {
      // (no lock: the file was closed, or never opened for writing)
    }
  }
}

/**
 * Take the lock of the file at `path` for writing: a file `<path>.lock` made only if it is not there, holding this
 * process's id. One whose process is gone (a program that ended without closing) is taken over. Returns its release.
 */
function lock(fs: NodeFs, path: string): () => void {
  const at = `${path}.lock`;
  const proc = (globalThis as unknown as { process: { pid: number; kill(pid: number, signal: 0): void } }).process;
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const fd = fs.openSync(at, "wx");
      fs.writeSync(fd, String(proc.pid));
      fs.closeSync(fd);
      return () => fs.rmSync(at, { force: true });
    } catch (error) {
      if ((error as { code?: string }).code !== "EEXIST") throw error;
      const holder = Number(fs.readFileSync(at, "utf8"));
      let alive = Number.isInteger(holder) && holder > 0;
      if (alive) {
        try {
          proc.kill(holder, 0);
        } catch (e) {
          // (no such process; one of another user's is alive)
          alive = (e as { code?: string }).code === "EPERM";
        }
      }
      if (alive) throw new FileInUseError(`${path} is open in another program (process ${holder}, ${at})`);
      fs.rmSync(at, { force: true });
    }
  }
  throw new FileInUseError(`${path}: its lock (${at}) could not be taken`);
}
