// The SDK in a Node.js program: a machine's own files in a directory of the system's temporary one, fetched images in
// ~/.cache/tidemark, files read and written on the file system, the modules read from the npm package (or the
// build's target/modules), the threads in worker_threads, and the internet straight through the host's sockets
// unless the program names a relay or no network.

import {
  createWriteStream,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  closeSync,
  renameSync,
  rmSync,
  rmdirSync,
  statSync,
} from "node:fs";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";

import { type FileAt, file } from "@tidemarksh/machine";

import { PACKAGED, kernelPackage } from "../assets.ts";
import type { Platform } from "../platform.ts";
import { webWorker } from "./threads.ts";

const pathOf = (at: FileAt) => {
  if (at.kind !== "file") throw new Error(`a program's files are of the file system: ${at.path} (give a file() place)`);
  return at.path;
};

/** The package's root (or the repository's): this file is four directories below either. */
const top = () => fileURLToPath(new URL("../../../../", import.meta.url));

/** A light machine's thread: its script (in @tidemarksh/user) behind `thread.ts`, shown as a Web Worker. */
function spawn(script: string) {
  const ext = import.meta.url.endsWith(".ts") ? "ts" : "js";
  const w = new Worker(new URL(`./thread.${ext}`, import.meta.url), { workerData: { script } });
  const t = {
    postMessage: (m: unknown, transfer?: Transferable[]) => w.postMessage(m, transfer as never),
    onmessage: null as ((event: { data: unknown }) => void) | null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  return t;
}

export const nodePlatform: Platform = {
  paths: true,
  assetsBase: () => `${join(top(), PACKAGED === undefined ? "target/modules" : "modules")}/`,
  lightFiles(kind, below, own) {
    if (!own || PACKAGED === undefined) return below;
    const kernels = dirname(createRequire(import.meta.url).resolve(`${kernelPackage(kind.isa)}/package.json`));
    return { ...below, kernel32: join(kernels, "vmlinux.wasm"), kernel64: join(kernels, "vmlinux-64.wasm") };
  },
  async bytes(url) {
    if (/^https?:/.test(url)) {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`${url}: ${response.status} ${response.statusText}`);
      return new Uint8Array(await response.arrayBuffer());
    }
    return new Uint8Array(readFileSync(url.startsWith("file:") ? fileURLToPath(url) : url));
  },
  scratch: (machine, name) => file(join(tmpdir(), `tidemark-${process.pid}`, machine, name)),
  async removeScratch(machine) {
    const mine = join(tmpdir(), `tidemark-${process.pid}`);
    rmSync(join(mine, machine), { recursive: true, force: true });
    // (and this program's directory, once no machine of its has files there)
    try {
      rmdirSync(mine);
    } catch {
      // (another machine's files are there, or it is gone)
    }
  },
  cache: (name) => file(join(homedir(), ".cache/tidemark", name)),
  exists: async (at) => existsSync(pathOf(at)),
  async head(at, n) {
    const fd = openSync(pathOf(at), "r");
    try {
      const head = new Uint8Array(n);
      return head.subarray(0, readSync(fd, head, 0, n, 0));
    } finally {
      closeSync(fd);
    }
  },
  size: async (at) => statSync(pathOf(at)).size,
  read: async (at) => new Uint8Array(readFileSync(pathOf(at))),
  async write(at, data) {
    const path = pathOf(at);
    mkdirSync(dirname(path), { recursive: true });
    const from =
      data instanceof ReadableStream
        ? Readable.fromWeb(data as never)
        : Readable.from([data instanceof Blob ? new Uint8Array(await data.arrayBuffer()) : data]);
    await pipeline(from, createWriteStream(path));
  },
  async fetchTo(url, at) {
    // (a program reaches any server itself: no relay is needed to fetch)
    const response = await fetch(url);
    if (!response.ok || response.body === null) throw new Error(`${url}: ${response.status}`);
    const path = pathOf(at);
    mkdirSync(dirname(path), { recursive: true });
    await pipeline(Readable.fromWeb(response.body as never), createWriteStream(`${path}.part`));
    renameSync(`${path}.part`, path);
  },
  net: { direct: true },
  threads: {
    machine: () => webWorker(new URL("../../../system/src/worker.ts", import.meta.url)),
    tools: () => webWorker(new URL("../../../system/src/image-worker.ts", import.meta.url)),
  },
  spawn: spawn as never,
  moduleBytes: (path) => Promise.resolve(new Uint8Array(readFileSync(path))),
};
