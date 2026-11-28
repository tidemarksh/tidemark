// Boots the program product's kernel (packages/user) in Node.js and prints its console, then why it stopped.
// `node tests/user/boot.mjs <directory of the kernels> <MiB> [initramfs] [command line]`.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Worker } from "node:worker_threads";
import { boot } from "../../packages/user/src/index.ts";

const [dir, mib, initramfs, commandLine = ""] = process.argv.slice(2);
const kernel = (name) => new WebAssembly.Module(readFileSync(join(dir, name)));

// Node.js's worker_threads, as the page's threads (Web Workers)
const spawn = (url) => {
  const w = new Worker(url);
  const t = {
    postMessage: (m) => w.postMessage(m),
    onmessage: null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  w.on("error", (e) => process.stdout.write(`\n[host] a thread failed: ${e.stack}\n`));
  return t;
};

const m = boot({
  kernel32: kernel("vmlinux.wasm"),
  kernel64: kernel("vmlinux-64.wasm"),
  mib: Number(mib),
  commandLine,
  initramfs: initramfs ? readFileSync(initramfs) : undefined,
  spawn,
  console: (text) => process.stdout.write(text),
});
process.stdout.write(`[host] a ${m.width}-bit memory of ${mib} MiB\n`);
process.stdout.write(`\n[host] the machine stopped: ${await m.stopped}\n`);
