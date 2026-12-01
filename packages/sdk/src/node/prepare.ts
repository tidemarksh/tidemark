// A prepared machine: a light machine booted once from an image, suspended once it is ready, and written out so that a
// page resumes it instead of booting (createMachine({ prepared })): its disk as it was then, its memory (the pieces
// that are not zeros), its devices' state, and what the page needs to make the same machine (machine.json).
//
// The state is the kernel's and the devices' as they ran: it resumes only on the same modules. machine.json names
// them (a digest of the kind's kernels and the devices' modules), and a page with others refuses it.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  createReadStream,
  createWriteStream,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { pipeline } from "node:stream/promises";
import { createGzip } from "node:zlib";

import { memoryWidth } from "@tidemarksh/user";

import type { MachineKind } from "../types.ts";
import { MAC, SUBNET, createMachine, diskBytes, lightFiles, ownLightFiles } from "./machine.ts";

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
  /** the memory's pieces that are not zeros, one after another, gzipped; the devices' state */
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
  httpPort: number;
  /** the directory the prepared machine is written to */
  out: string;
  assets?: string;
  log?: (text: string) => void;
}

/** The digest machine.json names the modules by: the kernel and the devices' module a machine of `mib` MiB runs on
 *  (a prepared machine has no screen). */
export function modulesDigest(files: ReturnType<typeof lightFiles>, mib: number) {
  const wide = memoryWidth(mib, null) === 64;
  const h = createHash("sha256");
  for (const f of wide ? [files.kernel64, files.devices64] : [files.kernel32, files.devices32])
    h.update(readFileSync(f));
  return h.digest("hex");
}

export async function prepare(o: PrepareOptions): Promise<PreparedMachine> {
  const say = o.log ?? (() => {});
  const isa = /^(x86_64|aarch64|riscv64)-light$/.exec(o.kind)?.[1] ?? "x86_64";
  const work = join(o.out, "work");
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  const vm = await createMachine({
    kind: o.kind,
    cpus: o.cpus,
    memoryMib: o.memoryMib,
    assets: o.assets,
    disks: [{ image: o.image, sizeGib: o.diskGib, keepAt: join(work, "disk.qcow2") }],
    keepStateAt: join(work, "state"),
  });
  const started = Date.now();
  await vm.start();
  say("booting until the server answers");
  for (;;) {
    try {
      if ((await vm.port(o.httpPort).fetch("/")).status > 0) break;
    } catch {
      if (Date.now() - started > 600_000) throw new Error(`nothing answered on port ${o.httpPort} in 10 minutes`);
      await new Promise((r) => setTimeout(r, 200));
    }
  }
  say(`ready after ${((Date.now() - started) / 1000).toFixed(1)} s; suspending`);
  await vm.suspend();
  vm.dispose();

  say("writing it out");
  const disk = join(work, "disk.qcow2");
  const bytes = diskBytes(disk);
  execFileSync("qemu-img", ["convert", "-c", "-O", "qcow2", disk, join(o.out, "disk.qcow2")]);
  await pipeline(
    createReadStream(join(work, "state", "memory")),
    createGzip(),
    createWriteStream(join(o.out, "memory.gz")),
  );
  copyFileSync(join(work, "state", "state"), join(o.out, "state"));
  rmSync(work, { recursive: true, force: true });
  const machine: PreparedMachine = {
    version: 1,
    kind: o.kind,
    cpus: o.cpus,
    memoryMib: o.memoryMib,
    mac: MAC,
    subnet: `${[SUBNET.base >>> 24, (SUBNET.base >> 16) & 0xff, (SUBNET.base >> 8) & 0xff, SUBNET.base & 0xff].join(".")}/${SUBNET.prefix}`,
    disk: { file: "disk.qcow2", bytes },
    memory: "memory.gz",
    state: "state",
    modules: modulesDigest(o.assets === undefined ? ownLightFiles(isa) : lightFiles(o.assets, isa), o.memoryMib),
  };
  writeFileSync(join(o.out, "machine.json"), `${JSON.stringify(machine, null, 2)}\n`);
  return machine;
}
