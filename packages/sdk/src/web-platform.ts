// The SDK in a page: a machine's own files and fetched images in the origin's private file system (OPFS), served files
// fetched, URLs fetched directly when their server allows the page (CORS) or through the relay, and no network unless
// the program names a relay.

import { type FileAt, type LightFiles, type MachineKind, fetchThroughRelay, opfs } from "@tidemarksh/machine";

import { PACKAGED, jsdelivr, kernelPackage } from "./assets.ts";
import type { Platform } from "./platform.ts";

/** The SDK's directory in OPFS: machines' own files (scratch/<machine>/) and fetched images (images/). */
const ROOT = "tidemark-sdk";

async function directoryOf(path: string, create: boolean): Promise<FileSystemDirectoryHandle> {
  let directory = await navigator.storage.getDirectory();
  for (const name of path.split("/").filter((p) => p !== "")) {
    directory = await directory.getDirectoryHandle(name, { create });
  }
  return directory;
}

async function fileOf(at: FileAt, create = false): Promise<FileSystemFileHandle> {
  if (at.kind !== "opfs") throw new Error(`a page has no file system: ${at.path} (give an opfs() place)`);
  const parts = at.path.split("/").filter((p) => p !== "");
  const directory = await directoryOf(parts.slice(0, -1).join("/"), create);
  return directory.getFileHandle(parts[parts.length - 1], { create });
}

export const webPlatform: Platform = {
  paths: false,
  assetsBase() {
    if (PACKAGED !== undefined) return `${jsdelivr("@tidemarksh/sdk", PACKAGED)}modules/`;
    return new URL("./", location.href).href;
  },
  lightFiles(kind: MachineKind, below: LightFiles, own: boolean) {
    if (!own || PACKAGED === undefined) return below;
    const k = jsdelivr(kernelPackage(kind.isa), PACKAGED);
    return { ...below, kernel32: `${k}vmlinux.wasm`, kernel64: `${k}vmlinux-64.wasm` };
  },
  async bytes(url) {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`${url}: ${response.status} ${response.statusText}`);
    return new Uint8Array(await response.arrayBuffer());
  },
  scratch: (machine, name) => opfs(`${ROOT}/scratch/${machine}/${name}`),
  async removeScratch(machine) {
    const scratch = await directoryOf(`${ROOT}/scratch`, true);
    await scratch.removeEntry(machine, { recursive: true }).catch(() => {});
  },
  cache: (name) => opfs(`${ROOT}/images/${name}`),
  async exists(at) {
    try {
      await fileOf(at);
      return true;
    } catch {
      return false;
    }
  },
  async head(at, n) {
    return new Uint8Array(await (await (await fileOf(at)).getFile()).slice(0, n).arrayBuffer());
  },
  async size(at) {
    return (await (await fileOf(at)).getFile()).size;
  },
  async read(at) {
    return new Uint8Array(await (await (await fileOf(at)).getFile()).arrayBuffer());
  },
  async write(at, data) {
    const writable = await (await fileOf(at, true)).createWritable();
    if (data instanceof ReadableStream) await data.pipeTo(writable);
    else {
      await writable.write(data as Blob | BufferSource);
      await writable.close();
    }
  },
  async fetchTo(url, at, relay, downloadWasm) {
    // (a file of this page's own site is fetched directly; another site's through the relay, which needs no CORS)
    const where = new URL(url, location.href);
    if (relay !== null && where.origin !== location.origin) {
      await fetchThroughRelay(downloadWasm, { url: relay, user: "", password: "" }, where.href, at);
      return;
    }
    const response = await fetch(where);
    if (!response.ok || response.body === null) throw new Error(`${where.href}: ${response.status}`);
    await this.write(at, response.body);
  },
  net: null,
};
