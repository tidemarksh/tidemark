// `tidemark`: a light machine in the terminal. Debian 13 (its cloud image, fetched once into ~/.cache/tidemark),
// logged in as root on the console, with the internet through the relay inside this process. Ctrl-] quits.
//
//   tidemark [--arch x86_64|aarch64] [--cpus N] [--mem MIB] [--disk GIB] [--data FILE] [--image FILE] [--no-net]
//
// --data keeps the machine's disk in FILE (made from the image the first time); without it the disk is a temporary
// file, removed when the machine stops.

import { createWriteStream, existsSync, mkdirSync, renameSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { parseArgs } from "node:util";
import { Worker } from "node:worker_threads";

import { boot } from "../../../user/src/index.ts";
import { makeDisk } from "./image.ts";

const { values: o } = parseArgs({
  options: {
    arch: { type: "string", default: process.arch === "arm64" ? "aarch64" : "x86_64" },
    cpus: { type: "string", default: "2" },
    mem: { type: "string", default: "2048" },
    disk: { type: "string", default: "16" },
    data: { type: "string" },
    image: { type: "string" },
    "no-net": { type: "boolean", default: false },
  },
});
const arch = o.arch === "aarch64" ? "aarch64" : "x86_64";
const debian = arch === "aarch64" ? "arm64" : "amd64";

/** Where the built modules and kernels are (this repository's build). */
const root = new URL("../../../../", import.meta.url).pathname;
const kernels = join(root, "target/third_party/linux", arch);
const engines = join(root, "packages/webui/public/engine", arch);
const devices = join(root, "packages/webui/public/user");
const imageTools = join(root, "packages/webui/public/x86_64-q35/tidemark.wasm");

const say = (text: string) => process.stderr.write(`[tidemark] ${text}\n`);

/** The cloud image: the one given, or Debian's, fetched once. */
async function image(): Promise<string> {
  if (o.image) return o.image;
  const cache = join(homedir(), ".cache/tidemark");
  mkdirSync(cache, { recursive: true });
  const file = join(cache, `debian-13-genericcloud-${debian}.qcow2`);
  if (existsSync(file)) return file;
  const url = `https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-${debian}.qcow2`;
  say(`fetching ${url}`);
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error(`${url}: ${response.status}`);
  await pipeline(Readable.fromWeb(response.body as never), createWriteStream(`${file}.part`));
  renameSync(`${file}.part`, file);
  return file;
}

const disk = o.data ?? join(tmpdir(), `tidemark-${process.pid}.qcow2`);
let bytes: number;
if (o.data && existsSync(o.data)) {
  const { statSync } = await import("node:fs");
  bytes = statSync(o.data).size;
} else {
  say("making the disk");
  bytes = await makeDisk(imageTools, await image(), disk, Number(o.disk) << 30);
}
const temporary = !o.data;

// cloud-init: root logs in on the console by itself (the console's getty is changed before it starts)
const getty = "/etc/systemd/system/serial-getty@hvc0.service.d";
const userData = `#cloud-config
hostname: tidemark
bootcmd:
  - mkdir -p ${getty}
  - printf '[Service]\\nExecStart=\\nExecStart=-/sbin/agetty --autologin root --noclear --keep-baud 115200,57600,38400,9600 - $TERM\\n' > ${getty}/autologin.conf
  - systemctl daemon-reload
`;
const encoder = new TextEncoder();

const spawn = (script: string) => {
  const w = new Worker(new URL("./thread.ts", import.meta.url), { workerData: { script } });
  const t = {
    postMessage: (m: unknown, transfer?: Transferable[]) => w.postMessage(m, transfer as never),
    onmessage: null as ((event: { data: unknown }) => void) | null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  w.on("error", (e: Error) => say(`a thread failed: ${e.stack}`));
  return t;
};

const module = async (dir: string, name: string) => {
  const { readFileSync } = await import("node:fs");
  return new WebAssembly.Module(readFileSync(join(dir, name)));
};

const net = !o["no-net"];
const m = boot({
  kernel32: await module(kernels, "vmlinux.wasm"),
  kernel64: await module(kernels, "vmlinux-64.wasm"),
  engine32: await module(engines, "engine.wasm"),
  engine64: await module(engines, "engine-64.wasm"),
  devices32: await module(devices, "devices.wasm"),
  devices64: await module(devices, "devices-64.wasm"),
  mib: Number(o.mem),
  cpus: Number(o.cpus),
  commandLine: "console=hvc0 root=/dev/vda1 ro quiet",
  disks: [{ file: disk, bytes }],
  seed: [
    { name: "meta-data", data: encoder.encode(`instance-id: tidemark-${temporary ? process.pid : "data"}\n`) },
    { name: "user-data", data: encoder.encode(userData) },
  ],
  nics: net ? [{ mac: "52:54:00:12:34:56", network: "tidemark" }] : [],
  networks: net
    ? [{ id: "tidemark", base: 0x0a00_0200, prefix: 24, services: true, internet: true, leases: new Uint8Array(0) }]
    : [],
  relay: net ? { url: "inprocess:", user: "", password: "" } : null,
  spawn,
  console: (text: string) => process.stdout.write(text),
  log: () => {},
} as Parameters<typeof boot>[0]);

const quit = (code: number) => {
  if (process.stdin.isTTY) process.stdin.setRawMode(false);
  if (temporary) rmSync(disk, { force: true });
  process.exit(code);
};
if (process.stdin.isTTY) process.stdin.setRawMode(true);
process.stdin.on("data", (chunk: Buffer) => {
  // Ctrl-]
  if (chunk.includes(0x1d)) quit(0);
  m.write(chunk);
});
say("starting (Ctrl-] quits)");
say(`stopped: ${await m.stopped}`);
quit(0);
