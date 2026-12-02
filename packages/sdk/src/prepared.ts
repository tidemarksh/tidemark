// A prepared machine (`tidemark prepare`): a light machine booted once from an image, suspended once it was ready, and
// written out (machine.json, its disk, its memory compressed with zstd, its devices' state). `prepared(url)` makes the options of a
// machine that goes on from there: its disk a new one over the prepared disk (read from its URL as the guest reads
// it), its memory fetched once and kept, its network as it was prepared on.

import { memoryWidth } from "@tidemarksh/user";

import { openAssets } from "./kinds.ts";
import type { Platform } from "./platform.ts";
import type { MachineOptions, NetOptions } from "./types.ts";
import { unzstd } from "./unzstd.ts";

/** What a prepared machine's machine.json says. */
interface PreparedMachine {
  version: 1;
  kind: string;
  cpus: number;
  memoryMib: number;
  mac: string;
  subnet: string;
  disk: { file: string; bytes: number };
  memory: string;
  state: string;
  modules: string;
}

const hex = (bytes: Uint8Array) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

/** The options of a machine that goes on from the machine prepared at `url` (the directory of its machine.json). */
export async function preparedOptions(
  platform: Platform,
  url: string,
  more: { net?: NetOptions; assets?: string } = {},
): Promise<MachineOptions> {
  const at = new URL(url.endsWith("/") ? url : `${url}/`, typeof location === "undefined" ? undefined : location.href);
  const said = new TextDecoder().decode(await platform.bytes(new URL("machine.json", at).href));
  const m = JSON.parse(said) as PreparedMachine;
  if (m.version !== 1) throw new Error(`a prepared machine of version ${String(m.version)}`);
  // (it goes on only on the kernel and the devices' module it was saved on)
  const assets = await openAssets(more.assets ?? platform.assetsBase(), platform, more.assets === undefined);
  const kind = assets.lightKinds.find((k) => k.kind === m.kind);
  if (kind === undefined) throw new Error(`no machine kind ${m.kind} is served at ${assets.base}`);
  const files = assets.lightFiles(kind);
  const wide = memoryWidth(m.memoryMib, null) === 64;
  const parts = await Promise.all(
    (wide ? [files.kernel64, files.devices64] : [files.kernel32, files.devices32]).map((u) => platform.bytes(u)),
  );
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  parts.reduce((offset, p) => (all.set(p, offset), offset + p.length), 0);
  if (hex(new Uint8Array(await crypto.subtle.digest("SHA-256", all))) !== m.modules) {
    throw new Error(
      "the prepared machine was made with other modules than those served here: it resumes only on the kernel and devices it was saved on (tidemark prepare makes it again)",
    );
  }
  // (its memory, kept by what machine.json says: prepared again, it is fetched again)
  const name = hex(
    new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(at.href + said))),
  ).slice(0, 24);
  const memory = platform.cache(`${name}.memory`);
  if (!(await platform.exists(memory))) {
    // (compressed: zstd (.zst, with a window no browser decodes by itself) or gzip; a server may send it as it is, or
    // say it is encoded so, which the browser undoes itself)
    const zstd = m.memory.endsWith(".zst");
    const [response, decoder] = await Promise.all([
      fetch(new URL(m.memory, at)),
      zstd ? platform.bytes(assets.unzstdWasm).then((wasm) => unzstd(wasm)) : new DecompressionStream("gzip"),
    ]);
    if (!response.ok || response.body === null) throw new Error(`${m.memory}: ${response.status}`);
    const encoded = response.headers.get("content-encoding")?.includes(zstd ? "zstd" : "gzip") ?? false;
    await platform.write(
      memory,
      encoded ? response.body : response.body.pipeThrough(decoder as ReadableWritablePair<Uint8Array, Uint8Array>),
    );
  }
  const state = await platform.bytes(new URL(m.state, at).href);
  return {
    kind: m.kind,
    cpus: m.cpus,
    memoryMib: m.memoryMib,
    // (the disk as it was prepared, at its URL, fetched as the machine reads it: the machine's disk is over it)
    disks: [{ image: new URL(m.disk.file, at).href, lazy: true }],
    nic: { mac: m.mac, subnet: m.subnet },
    restore: { state, memory },
    ...(more.net !== undefined ? { net: more.net } : {}),
    ...(more.assets !== undefined ? { assets: more.assets } : {}),
  };
}
