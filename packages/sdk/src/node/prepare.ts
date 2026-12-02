// A prepared machine: a light machine booted once from an image, suspended once it is ready, and written out so that a
// page resumes it instead of booting (`prepared(url)`): its disk as it was then, its memory (the pieces that are not
// zeros), its devices' state, and what the page needs to make the same machine (machine.json).
//
// The state is the kernel's and the devices' as they ran: it resumes only on the same modules. machine.json names
// them (a digest of the kind's kernels and the devices' modules), and a page with others refuses it.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  createReadStream,
  createWriteStream,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { pipeline } from "node:stream/promises";
import { constants, createZstdCompress } from "node:zlib";

import { type LightFiles, file } from "@tidemarksh/machine";
import { memoryWidth } from "@tidemarksh/user";

import { openAssets } from "../kinds.ts";
import { MAC, SUBNET, makeMachine } from "../machine.ts";
import type { MachineKind } from "../types.ts";
import { UNZSTD_WINDOW_LOG } from "../unzstd.ts";
import { nodePlatform } from "./platform.ts";

/** What machine.json says. */
export interface PreparedMachine {
  version: 1;
  kind: MachineKind;
  cpus: number;
  memoryMib: number;
  /** the card's address and the network the guest is on (its address is one of it) */
  mac: string;
  subnet: string;
  /** the disk (a compressed qcow2) and its size as a disk */
  disk: { file: string; bytes: number };
  /** the memory's pieces that are not zeros, one after another, compressed with zstd; the devices' state */
  memory: string;
  state: string;
  /** the SHA-256 of the kernel and the devices' module the machine runs on (those of its memory's width), one after
   *  the other */
  modules: string;
}

export interface PrepareOptions {
  /** the disk image (a file, or a URL fetched once) */
  image: string;
  kind: MachineKind;
  cpus: number;
  memoryMib: number;
  diskGib: number;
  /** ready when an HTTP server answers on this port of the guest */
  httpPort?: number;
  /** ready when this shell command succeeds in the guest (through its guest agent) */
  ready?: string;
  /** the directory the prepared machine is written to */
  out: string;
  assets?: string;
  log?: (text: string) => void;
}

/** The digest machine.json names the modules by: the kernel and the devices' module a machine of `mib` MiB runs on
 *  (a prepared machine has no screen). */
export function modulesDigest(files: LightFiles, mib: number) {
  const wide = memoryWidth(mib, null) === 64;
  const h = createHash("sha256");
  for (const f of wide ? [files.kernel64, files.devices64] : [files.kernel32, files.devices32])
    h.update(readFileSync(f));
  return h.digest("hex");
}

/** A qcow2 image's size as a disk, and the name of the image it is over (none: over none). */
function qcow2Header(path: string): { bytes: number; below: string | null } {
  const fd = openSync(path, "r");
  try {
    const head = Buffer.alloc(32);
    readSync(fd, head, 0, 32, 0);
    const at = Number(head.readBigUInt64BE(8));
    const length = head.readUInt32BE(16);
    if (at === 0) return { bytes: Number(head.readBigUInt64BE(24)), below: null };
    const name = Buffer.alloc(length);
    readSync(fd, name, 0, length, at);
    return { bytes: Number(head.readBigUInt64BE(24)), below: name.toString("utf8") };
  } finally {
    closeSync(fd);
  }
}

export async function prepare(o: PrepareOptions): Promise<PreparedMachine> {
  const say = o.log ?? (() => {});
  const work = join(o.out, "work");
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  const disk = join(work, "disk.qcow2");
  const vm = await makeMachine(nodePlatform, {
    kind: o.kind,
    cpus: o.cpus,
    memoryMib: o.memoryMib,
    ...(o.assets !== undefined ? { assets: o.assets } : {}),
    disks: [{ image: o.image, sizeGib: o.diskGib, at: file(disk) }],
    saveAt: file(join(work, "memory")),
  });
  const logs: string[] = [];
  vm.on("log", (line) => {
    logs.push(line);
    if (logs.length > 100) logs.shift();
  });
  const started = Date.now();
  await vm.start();
  if (o.httpPort === undefined && o.ready === undefined)
    throw new Error("say when the machine is ready: a port or a command");
  say(o.httpPort !== undefined ? "booting until the server answers" : "booting until the command succeeds");
  for (;;) {
    try {
      // (a try that is not answered in 3 s is given up: the guest may not be reachable yet)
      const signal = AbortSignal.timeout(3000);
      if (o.httpPort !== undefined && (await vm.port(o.httpPort).fetch("/", { signal })).status > 0) break;
      if (o.ready !== undefined && (await vm.exec("/bin/sh", ["-c", o.ready])).code === 0) break;
    } catch {
      // not yet
    }
    if (Date.now() - started > 600_000) throw new Error("the machine was not ready in 10 minutes");
    await new Promise((r) => setTimeout(r, 1000));
  }
  say(`ready after ${((Date.now() - started) / 1000).toFixed(1)} s; suspending`);
  const saved = await vm.suspend().catch((error: unknown) => {
    // (why it could not be suspended is in the machine's log)
    throw new Error(`${error instanceof Error ? error.message : String(error)}:\n${logs.slice(-20).join("\n")}`);
  });
  writeFileSync(join(o.out, "state"), saved.state);
  vm.dispose();

  say("writing it out");
  // (the disk is over the image, which qemu-img finds by the name the disk gives it, beside the disk)
  const header = qcow2Header(disk);
  if (header.below !== null) {
    const image = /^https?:/.test(o.image) ? join(homedir(), ".cache/tidemark", header.below) : resolve(o.image);
    if (!existsSync(join(work, header.below))) symlinkSync(image, join(work, header.below));
  }
  execFileSync("qemu-img", ["convert", "-c", "-O", "qcow2", disk, join(o.out, "disk.qcow2")]);
  // (zstd with a long window, as the SDK's decoder takes: about a fifth smaller than gzip, and two fifths with the
  // window; the compressing takes minutes, the decoding a second or two)
  const zstd = createZstdCompress({
    params: {
      [constants.ZSTD_c_compressionLevel]: 19,
      [constants.ZSTD_c_windowLog]: UNZSTD_WINDOW_LOG,
      [constants.ZSTD_c_enableLongDistanceMatching]: 1,
    },
  });
  await pipeline(createReadStream(join(work, "memory")), zstd, createWriteStream(join(o.out, "memory.zst")));
  rmSync(work, { recursive: true, force: true });
  const assets = await openAssets(o.assets ?? nodePlatform.assetsBase(), nodePlatform, o.assets === undefined);
  const kind = assets.lightKinds.find((k) => k.kind === o.kind);
  if (kind === undefined) throw new Error(`no machine kind ${o.kind} is served at ${assets.base}`);
  const machine: PreparedMachine = {
    version: 1,
    kind: o.kind,
    cpus: o.cpus,
    memoryMib: o.memoryMib,
    mac: MAC,
    subnet: SUBNET,
    disk: { file: "disk.qcow2", bytes: header.bytes },
    memory: "memory.zst",
    state: "state",
    modules: modulesDigest(assets.lightFiles(kind), o.memoryMib),
  };
  writeFileSync(join(o.out, "machine.json"), `${JSON.stringify(machine, null, 2)}\n`);
  return machine;
}
