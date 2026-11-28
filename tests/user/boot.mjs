// Boots the program product's kernel (packages/user) in Node.js and prints its console, then why it stopped.
// `node --import ./tests/user/ts-loader.mjs tests/user/boot.mjs <directory of the kernels> <directory of the engine's
// modules> <MiB> [initramfs] [command line]`.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Worker } from "node:worker_threads";
import { boot } from "../../packages/user/src/index.ts";

const [kernels, engines, mib, initramfs, commandLine = ""] = process.argv.slice(2);
const module = (dir, name) => new WebAssembly.Module(readFileSync(join(dir, name)));

// Node.js's worker_threads, as the page's threads (Web Workers)
const spawn = (url) => {
  const w = new Worker(url);
  const t = {
    postMessage: (m, transfer) => w.postMessage(m, transfer),
    onmessage: null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  w.on("error", (e) => process.stdout.write(`\n[host] a thread failed: ${e.stack}\n`));
  return t;
};

const m = boot({
  kernel32: module(kernels, "vmlinux.wasm"),
  kernel64: module(kernels, "vmlinux-64.wasm"),
  engine32: module(engines, "engine.wasm"),
  engine64: module(engines, "engine-64.wasm"),
  mib: Number(mib),
  commandLine,
  initramfs: initramfs ? readFileSync(initramfs) : undefined,
  spawn,
  console: (text) => process.stdout.write(text),
  log: (text) => process.stdout.write(`[host] ${text}\n`),
});
process.stdout.write(`[host] a ${m.width}-bit memory of ${mib} MiB\n`);
process.stdout.write(`\n[host] the machine stopped: ${await m.stopped}\n`);
process.exit(0);
