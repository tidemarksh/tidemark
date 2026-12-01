#!/usr/bin/env node
// `tidemark`: a light machine in the terminal. Debian 13 (its cloud image, fetched once into ~/.cache/tidemark), its
// console here, the internet through the relay inside this process. Ctrl-] quits.
//
//   tidemark [--arch x86_64|aarch64|riscv64] [--cpus N] [--mem MIB] [--disk GIB] [--data FILE] [--image FILE|URL] [--user NAME]
//
// --data keeps the machine's disk in FILE (made from the image the first time); without it the disk goes when the
// machine stops. The user (default `dev`, password `dev`) may use sudo.
//
// `tidemark prepare`: a prepared machine for a page to resume instead of booting (prepare.ts), written to DIR.
//
//   tidemark prepare --image FILE|URL (--http-port PORT | --ready COMMAND) --out DIR
//                    [--arch x86_64|aarch64|riscv64] [--cpus N] [--mem MIB] [--disk GIB]
//
// The image boots on a light machine until an HTTP server answers on PORT, or COMMAND succeeds in the guest (through
// its guest agent, which the image then has), and is suspended there. qemu-img compresses its disk.

import { parseArgs } from "node:util";

import { createMachine, file } from "./index.ts";
import { prepare } from "./prepare.ts";

/** The instruction set `--arch` names (x86-64 for any other name). */
const isaOf = (arch: string | undefined) => (arch === "aarch64" || arch === "riscv64" ? arch : "x86_64");

const say = (text: string) => process.stderr.write(`[tidemark] ${text}\n`);

if (process.argv[2] === "prepare") {
  const { values: p } = parseArgs({
    args: process.argv.slice(3),
    options: {
      image: { type: "string" },
      "http-port": { type: "string" },
      ready: { type: "string" },
      out: { type: "string" },
      arch: { type: "string", default: process.arch === "arm64" ? "aarch64" : "x86_64" },
      cpus: { type: "string", default: "4" },
      mem: { type: "string", default: "4096" },
      disk: { type: "string", default: "16" },
    },
  });
  if (p.image === undefined || (p["http-port"] === undefined && p.ready === undefined) || p.out === undefined) {
    say(
      "tidemark prepare --image FILE|URL (--http-port PORT | --ready COMMAND) --out DIR [--arch A] [--cpus N] [--mem MIB] [--disk GIB]",
    );
    process.exit(2);
  }
  const started = Date.now();
  await prepare({
    image: p.image,
    kind: `${isaOf(p.arch)}-light`,
    cpus: Number(p.cpus),
    memoryMib: Number(p.mem),
    diskGib: Number(p.disk),
    ...(p["http-port"] !== undefined ? { httpPort: Number(p["http-port"]) } : {}),
    ...(p.ready !== undefined ? { ready: p.ready } : {}),
    out: p.out,
    log: say,
  });
  say(`prepared in ${p.out} (${Math.round((Date.now() - started) / 1000)} s)`);
  process.exit(0);
}

const { values: o } = parseArgs({
  options: {
    arch: { type: "string", default: process.arch === "arm64" ? "aarch64" : "x86_64" },
    cpus: { type: "string", default: "2" },
    mem: { type: "string", default: "2048" },
    disk: { type: "string", default: "16" },
    data: { type: "string" },
    image: { type: "string" },
    user: { type: "string", default: "dev" },
  },
});
const arch = isaOf(o.arch);
// (Debian makes no genericcloud image for riscv64: the generic one, with cloud-init too)
const images = {
  x86_64: "genericcloud-amd64",
  aarch64: "genericcloud-arm64",
  riscv64: "generic-riscv64",
};
const image = o.image ?? `https://cloud.debian.org/images/cloud/trixie/latest/debian-13-${images[arch]}.qcow2`;
say("making the machine");
const vm = await createMachine({
  kind: `${arch}-light`,
  cpus: Number(o.cpus),
  memoryMib: Number(o.mem),
  disks: [{ image, sizeGib: Number(o.disk), ...(o.data !== undefined ? { at: file(o.data) } : {}) }],
  cloudInit: { user: o.user, password: o.user },
});
const quit = (code: number) => {
  if (process.stdin.isTTY) process.stdin.setRawMode(false);
  vm.dispose();
  process.exit(code);
};
const typed = new Set<(data: string) => void>();
vm.attachTerminal({
  write: (data) => process.stdout.write(data),
  onData: (listener) => {
    typed.add(listener);
    return { dispose: () => typed.delete(listener) };
  },
});
if (process.stdin.isTTY) process.stdin.setRawMode(true);
process.stdin.on("data", (chunk: Buffer) => {
  // Ctrl-]
  if (chunk.includes(0x1d)) quit(0);
  for (const l of typed) l(chunk.toString("utf8"));
});
vm.on("state", (state) => {
  if (state === "stopped") quit(0);
});
say(`starting (Ctrl-] quits; log in as ${o.user}, password ${o.user})`);
await vm.start();
