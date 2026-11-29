// Disk images in Node.js, by the image tools of the machine's module (`tm_image_*`, as the page's image worker uses
// them): a cloud image (qcow2, compressed or not, or raw) written anew as a disk the machine runs on, and grown.

import { closeSync, fstatSync, ftruncateSync, fsyncSync, openSync, readFileSync, readSync, writeSync } from "node:fs";

const CHUNK = 4 << 20;

interface Handle {
  read(into: Uint8Array, options?: { at?: number }): number;
  write(from: Uint8Array, options?: { at?: number }): number;
  getSize(): number;
  truncate(size: number): void;
  flush(): void;
  close(): void;
}

function handle(path: string, writable: boolean): Handle {
  const fd = openSync(path, writable ? "w+" : "r");
  return {
    read: (into, o) => readSync(fd, into, 0, into.length, o?.at ?? 0),
    write: (from, o) => writeSync(fd, from, 0, from.length, o?.at ?? 0),
    getSize: () => fstatSync(fd).size,
    truncate: (size) => ftruncateSync(fd, size),
    flush: () => fsyncSync(fd),
    close: () => closeSync(fd),
  };
}

/** Write the image at `from` anew at `to` as a disk of at least `size` bytes; returns the disk's size. */
export async function makeDisk(module: string, from: string, to: string, size: number): Promise<number> {
  const memory = new WebAssembly.Memory({ initial: 1024, maximum: 65536, shared: true });
  const files: Handle[] = [handle(to, true), handle(from, false)];
  const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr >>> 0, len);
  const logged: string[] = [];
  const storage = (k: number) => {
    const f = files[k];
    if (!f) throw new Error(`no storage ${k}`);
    return f;
  };
  // (1: the whole length moved; 0: not, logged)
  const attempt = (work: () => boolean): number => {
    try {
      return work() ? 1 : 0;
    } catch (error) {
      logged.push(String(error));
      return 0;
    }
  };
  const host: Record<string, (...args: number[]) => number | void> = {
    host_log: (ptr, len) => void logged.push(new TextDecoder().decode(bytes(ptr, len).slice())),
    host_storage_size: (k) => storage(k).getSize(),
    host_storage_read: (k, at, ptr, len) => attempt(() => storage(k).read(bytes(ptr, len), { at }) === len),
    host_storage_write: (k, at, ptr, len) => attempt(() => storage(k).write(bytes(ptr, len), { at }) === len),
    host_storage_set_size: (k, size) => attempt(() => (storage(k).truncate(size), true)),
    host_storage_flush: (k) => attempt(() => (storage(k).flush(), true)),
  };
  const compiled = new WebAssembly.Module(readFileSync(module));
  const stub = (where: string, name: string) => () => {
    throw new Error(`the image tools called ${where}.${name}`);
  };
  const imports: Record<string, Record<string, unknown>> = {
    env: {
      memory,
      guest: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
    },
    host: {},
    engine: {},
  };
  for (const i of WebAssembly.Module.imports(compiled)) {
    if (i.kind !== "function") continue;
    const table = imports[i.module] ?? (imports[i.module] = {});
    if (table[i.name] === undefined) table[i.name] = (i.module === "host" && host[i.name]) || stub(i.module, i.name);
  }
  const x = new WebAssembly.Instance(compiled, imports as WebAssembly.Imports).exports as Record<string, any>;
  const failed = (what: string) => new Error(`${what}${logged.length > 0 ? `: ${logged.join("; ")}` : ""}`);
  const buffer = x.tm_alloc(CHUNK) >>> 0;
  try {
    const head = new Uint8Array(512);
    files[1].read(head, { at: 0 });
    bytes(buffer, head.length).set(head);
    let disk: number;
    if (x.tm_image_probe(buffer, head.length) === 1) {
      disk = x.tm_image_convert_begin();
      if (disk < 0) throw failed(`${from} cannot be read`);
      for (let done = 0; done < disk;) {
        done = x.tm_image_convert_next(CHUNK * 4);
        if (done < 0) throw failed(`${from} cannot be read`);
      }
    } else {
      const raw = files[1].getSize();
      disk = Math.ceil(raw / 512) * 512;
      if (x.tm_image_create(disk) !== 1) throw failed(`${to} cannot be made`);
      for (let at = 0; at < raw; at += CHUNK) {
        const n = files[1].read(bytes(buffer, Math.min(CHUNK, raw - at)), { at });
        if (x.tm_image_import(at, buffer, n) !== 1) throw failed(`${to} cannot be written`);
      }
    }
    if (size > disk) {
      if (x.tm_image_grow(size) !== 1) throw failed(`${to} cannot be grown`);
      disk = size;
    }
    if (x.tm_image_close() !== 1) throw failed(`${to} cannot be flushed`);
    return disk;
  } finally {
    for (const f of files) f.close();
  }
}
