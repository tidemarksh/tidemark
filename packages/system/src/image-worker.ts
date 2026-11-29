// The image tools' thread: the VM's wasm module on a memory of its own (no machine), working on one disk image file
// at a time through its `tm_image_*` exports. The page drives it with requests (`ImageRequest`) and hears a reply
// for each (`ImageReply`), and progress while a disk image is imported.

import { type SyncAccessHandle, missingImports, openSyncHandle, storageImports } from "@tidemarksh/machine";

export type ImageRequest = { id: number } & (
  | { op: "load"; wasmUrl: string }
  /** a new, empty image of `size` bytes */
  | { op: "create"; path: string[]; size: number }
  /** a new image of `size` bytes over the image named `below` (its backing file) */
  | { op: "over"; path: string[]; size: number; below: string }
  /** a raw or qcow2 disk image from a file the user picked, written anew in this format; replies its size */
  | { op: "import"; path: string[]; file: File }
  /** make the image `size` bytes (never smaller) */
  | { op: "grow"; path: string[]; size: number }
  /** a password's SHA-512 crypt hash, with this salt; replies the hash */
  | { op: "hash"; password: string; salt: Uint8Array }
  /** replies the image's size; `below`: the images it is over, by the names it gives them */
  | { op: "open"; path: string[]; below?: { path: string[]; name: string }[] }
  /** replies the bytes, or null when they are all zeros */
  | { op: "read"; offset: number; length: number }
  | { op: "close" }
);

export type ImageReply =
  | { id: number; ok: true; value?: number | string | ArrayBuffer | null }
  | { id: number; ok: false; error: string }
  /** `total`: what the progress counts up to, when it is not the file's size */
  | { id: number; progress: number; total?: number };

// (the worker's global scope, typed as much as is used)
const scope = globalThis as unknown as {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  onmessage: ((event: MessageEvent<ImageRequest>) => void) | null;
};

/** Bytes moved between the file and the image at a time. */
const CHUNK = 4 << 20;

let exports: Record<string, any> | undefined;
let memory: WebAssembly.Memory;
let buffer = 0;
/** storage 0: the image worked on; storage 1: the file being imported (read only) */
const files: SyncAccessHandle[] = [];
/** what the module logged during the current request */
let logged: string[] = [];

const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr >>> 0, len);

async function load(wasmUrl: string): Promise<void> {
  const response = await fetch(wasmUrl);
  if (!response.ok) throw new Error(`cannot read the VM's module at ${wasmUrl}: ${response.status}`);
  const module = await WebAssembly.compile(await response.arrayBuffer());
  memory = new WebAssembly.Memory({ initial: 1024, maximum: 65536, shared: true });
  const host: Record<string, unknown> = {
    host_log: (ptr: number, len: number) => logged.push(new TextDecoder().decode(bytes(ptr, len).slice())),
    ...storageImports(files, bytes, (error) => logged.push(String(error))),
  };
  const imports = {
    // (the module also has the guest's memory, which the image tools do not use: a page of it)
    env: {
      memory,
      guest: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
      tm_guest_unreplaced: () => {
        throw new Error("a guest-memory function of the module has no body (it was not built by cargo xtask wasm)");
      },
    },
    host: { ...host, ...missingImports(module, host, "to the image tools") },
    // (the image tools run no machine: no engine)
    engine: missingImports(module, {}, "to the image tools", "engine"),
  } as WebAssembly.Imports;
  const instance = await WebAssembly.instantiate(module, imports);
  exports = instance.exports as Record<string, any>;
  buffer = exports.tm_alloc(CHUNK) >>> 0;
}

function x(): Record<string, any> {
  if (exports === undefined) throw new Error("the image tools are not loaded");
  return exports;
}

/** A call into the module that failed, with what it logged. */
function failed(what: string): Error {
  return new Error(`${what}${logged.length > 0 ? `: ${logged.join("; ")}` : ""}`);
}

async function open(path: string[], create: boolean): Promise<void> {
  closeFiles();
  files.push(await openSyncHandle(path, { create }));
}

function closeFiles(): void {
  for (const file of files.splice(0)) file.close();
}

/** The synchronous file reader of workers (not in the DOM's types). */
declare const FileReaderSync: { new (): { readAsArrayBuffer(blob: Blob): ArrayBuffer } };

/** A file the user picked, as storage the module reads synchronously (`FileReaderSync`, which workers have). */
function readOnly(file: File): SyncAccessHandle {
  const reader = new FileReaderSync();
  const refused = () => {
    throw new Error("the imported file is read only");
  };
  return {
    getSize: () => file.size,
    read: (into: Uint8Array, options?: { at?: number }) => {
      const at = options?.at ?? 0;
      const data = new Uint8Array(reader.readAsArrayBuffer(file.slice(at, at + into.length)));
      into.set(data);
      return data.length;
    },
    write: refused,
    truncate: refused,
    flush: () => {},
    close: () => {},
  } as unknown as SyncAccessHandle;
}

async function importImage(id: number, path: string[], file: File): Promise<number> {
  await open(path, true);
  const head = new Uint8Array(await file.slice(0, 512).arrayBuffer());
  bytes(buffer, head.length).set(head);
  const qcow2 = x().tm_image_probe(buffer, head.length) === 1;
  let size: number;
  if (qcow2) {
    // read anew (whatever version, compressed or not) and written in this format; progress is in bytes of the
    // virtual disk
    files[1] = readOnly(file);
    size = x().tm_image_convert_begin();
    if (size < 0) throw failed("the qcow2 image cannot be imported");
    for (let done = 0; done < size;) {
      done = x().tm_image_convert_next(CHUNK * 4);
      if (done < 0) throw failed("the qcow2 image cannot be imported");
      scope.postMessage({ id, progress: done, total: size } satisfies ImageReply);
    }
  } else {
    // a raw image: its size rounded up to whole sectors
    size = Math.ceil(file.size / 512) * 512;
    if (x().tm_image_create(size) !== 1) throw failed("the image cannot be made");
    for (let at = 0; at < file.size; at += CHUNK) {
      const piece = new Uint8Array(await file.slice(at, at + CHUNK).arrayBuffer());
      bytes(buffer, piece.length).set(piece);
      if (x().tm_image_import(at, buffer, piece.length) !== 1) throw failed("the image cannot be written");
      scope.postMessage({ id, progress: at + piece.length } satisfies ImageReply);
    }
  }
  if (x().tm_image_close() !== 1) throw failed("the image cannot be flushed");
  closeFiles();
  return size;
}

function isZero(data: Uint8Array): boolean {
  const words = new BigUint64Array(data.buffer, data.byteOffset, data.byteLength >> 3);
  for (const word of words) if (word !== 0n) return false;
  for (let k = words.length << 3; k < data.length; k++) if (data[k] !== 0) return false;
  return true;
}

async function handle(request: ImageRequest): Promise<number | string | ArrayBuffer | null | undefined> {
  switch (request.op) {
    case "load":
      await load(request.wasmUrl);
      return undefined;
    case "create":
      await open(request.path, true);
      if (x().tm_image_create(request.size) !== 1) throw failed("the image cannot be made");
      if (x().tm_image_close() !== 1) throw failed("the image cannot be flushed");
      closeFiles();
      return undefined;
    case "over": {
      await open(request.path, true);
      const name = new TextEncoder().encode(request.below);
      bytes(buffer, name.length).set(name);
      if (x().tm_image_create_over(request.size, buffer, name.length) !== 1) throw failed("the image cannot be made");
      if (x().tm_image_close() !== 1) throw failed("the image cannot be flushed");
      closeFiles();
      return undefined;
    }
    case "import":
      return importImage(request.id, request.path, request.file);
    case "grow": {
      await open(request.path, false);
      if (x().tm_image_open() < 0) throw failed("the image cannot be opened");
      if (x().tm_image_grow(request.size) !== 1) throw failed("the image cannot be grown");
      if (x().tm_image_close() !== 1) throw failed("the image cannot be flushed");
      closeFiles();
      return undefined;
    }
    case "open": {
      // (a machine that runs on the image holds its file: opening it then fails, as it should)
      await open(request.path, false);
      for (const [k, b] of (request.below ?? []).entries()) {
        files.push(await openSyncHandle(b.path, { create: false }));
        const name = new TextEncoder().encode(b.name);
        bytes(buffer, name.length).set(name);
        x().tm_image_below(k + 1, buffer, name.length);
      }
      const size = x().tm_image_open();
      if (size < 0) throw failed("the image cannot be opened");
      return size;
    }
    case "read": {
      if (request.length > CHUNK) throw new Error(`reads are of at most ${CHUNK} bytes`);
      if (x().tm_image_read(request.offset, buffer, request.length) !== 1) throw failed("the image cannot be read");
      const data = bytes(buffer, request.length).slice();
      return isZero(data) ? null : data.buffer;
    }
    case "close":
      x().tm_image_close();
      closeFiles();
      return undefined;
    case "hash": {
      const password = new TextEncoder().encode(request.password);
      if (password.length + request.salt.length + 256 > CHUNK) throw new Error("the password is too long");
      bytes(buffer, password.length).set(password);
      bytes(buffer + password.length, request.salt.length).set(request.salt);
      const out = buffer + password.length + request.salt.length;
      const n = x().tm_password_hash(buffer, password.length, buffer + password.length, request.salt.length, out, 256);
      if (n < 0) throw failed("the password cannot be hashed");
      return new TextDecoder().decode(bytes(out, n).slice());
    }
  }
}

scope.onmessage = async (event) => {
  const request = event.data;
  logged = [];
  try {
    const value = await handle(request);
    scope.postMessage(
      { id: request.id, ok: true, value } satisfies ImageReply,
      value instanceof ArrayBuffer ? [value] : [],
    );
  } catch (error) {
    closeFiles();
    const message = error instanceof Error ? error.message : String(error);
    scope.postMessage({ id: request.id, ok: false, error: message } satisfies ImageReply);
  }
};
