// The disks' thread: it serves the disks' requests and the CD/DVD drives' reads against their images (the devices' module's `tm_u_run_disk`, for
// as long as the machine runs), as the system product's files thread does. An image is a file: in Node.js, of the
// file system; in a browser, of the origin's private file system (OPFS), through a synchronous access handle.
import { EngineThread } from "@tidemarksh/engine";
import { remoteHandle } from "@tidemarksh/machine";
import { type SyncFile, devicesInstance } from "./devices.ts";
import type { DiskImage, DiskStart } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
const log = (text: string) => port.post({ kind: "log", text });
port.listen((m) => {
  if ((m as DiskStart).kind === "start") void serve(m as DiskStart);
});

async function serve(s: DiskStart) {
  const files: SyncFile[] = [];
  // (the disks' images, then the CD/DVD drives', then the images the disks are over: storage 0, 1, ... in the
  // devices' module)
  for (const d of [...s.disks, ...s.cds, ...s.below]) files.push(await open(d));
  const engine = new EngineThread(s.engine.module, s.engineMemory, s.guest, s.engine.shared, s.engineRoom, [], log);
  const devices = devicesInstance(s.devices, s.guest, engine.exports, s.devicesRoom, files, log);
  if (devices.exports.tm_u_run_disk() !== 0) log("the disks' thread stopped: an image could not be used");
}

/** Node.js has a process; a browser's worker does not. */
const inNode =
  typeof (globalThis as { process?: { versions?: { node?: string } } }).process?.versions?.node === "string";

async function open(d: DiskImage): Promise<SyncFile> {
  if (inNode) return openNode(d.file);
  // (a copy of a file at a URL, filled as it is read)
  if (d.remote) {
    const r = d.remote;
    return asSyncFile(remoteHandle(await opfsHandle(d.file), await opfsHandle(r.fetched, true), r.url, r.size));
  }
  return asSyncFile(await opfsHandle(d.file));
}

// (Node.js's file system, as far as this needs it: the page's build has no Node.js types)
interface NodeFs {
  openSync(path: string, flags: string): number;
  fstatSync(fd: number): { size: number };
  readSync(fd: number, into: Uint8Array, at: number, len: number, position: number): number;
  writeSync(fd: number, from: Uint8Array, at: number, len: number, position: number): number;
  ftruncateSync(fd: number, size: number): void;
  fsyncSync(fd: number): void;
}

async function openNode(path: string): Promise<SyncFile> {
  // (a name the browser's build does not take for a module of its own)
  const fs = (await import(/* @vite-ignore */ `node:${"fs"}`)) as NodeFs;
  const fd = fs.openSync(path, "r+");
  const ok = (f: () => void) => {
    try {
      f();
      return true;
    } catch (e) {
      log(`disk ${path}: ${String(e)}`);
      return false;
    }
  };
  return {
    size: () => fs.fstatSync(fd).size,
    read: (offset, into) =>
      ok(() => {
        let done = 0;
        while (done < into.length) {
          const n = fs.readSync(fd, into, done, into.length - done, offset + done);
          if (n === 0) throw new Error(`read past the end at ${offset + done}`);
          done += n;
        }
      }),
    write: (offset, from) =>
      ok(() => {
        let done = 0;
        while (done < from.length) done += fs.writeSync(fd, from, done, from.length - done, offset + done);
      }),
    truncate: (size) => ok(() => fs.ftruncateSync(fd, size)),
    flush: () => ok(() => fs.fsyncSync(fd)),
  };
}

// (the origin's private file system's synchronous handle, as far as this needs it)
interface SyncHandle {
  getSize(): number;
  read(into: Uint8Array, options: { at: number }): number;
  write(from: Uint8Array, options: { at: number }): number;
  truncate(size: number): void;
  flush(): void;
  close(): void;
}

async function opfsHandle(path: string, create = false): Promise<SyncHandle> {
  let dir = await navigator.storage.getDirectory();
  const parts = path.split("/").filter((p) => p !== "");
  for (const p of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(p);
  const handle = await dir.getFileHandle(parts[parts.length - 1], { create });
  return (await (
    handle as unknown as { createSyncAccessHandle(): Promise<SyncHandle> }
  ).createSyncAccessHandle()) as SyncHandle;
}

function asSyncFile(h: SyncHandle): SyncFile {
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
    truncate: (size) => (h.truncate(size), true),
    flush: () => (h.flush(), true),
  };
}
