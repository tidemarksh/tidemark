// The page of the browser's check (run.mjs): boots the program product's kernel (packages/user) with Web Workers, and
// sends the console and why the machine stopped to the server.
import { boot } from "../../../packages/user/src/index.ts";

const bytes = async (path: string) => new Uint8Array(await (await fetch(path)).arrayBuffer());
const params = new URLSearchParams(location.search);
let console = "";
const machine = boot({
  kernel32: await WebAssembly.compile(await bytes("/kernel/vmlinux.wasm")),
  kernel64: await WebAssembly.compile(await bytes("/kernel/vmlinux-64.wasm")),
  engine32: await WebAssembly.compile(await bytes("/engine/engine.wasm")),
  engine64: await WebAssembly.compile(await bytes("/engine/engine-64.wasm")),
  devices32: await WebAssembly.compile(await bytes("/user/devices.wasm")),
  devices64: await WebAssembly.compile(await bytes("/user/devices-64.wasm")),
  mib: Number(params.get("mib") ?? "256"),
  commandLine: params.get("cmdline") ?? "console=hvc0",
  initramfs: await bytes("/initramfs.cpio"),
  spawn: (url) => new Worker(url, { type: "module" }),
  console: (text) => {
    console += text;
  },
  log: (text) => {
    console += `[host] ${text}\n`;
  },
});
const why = await machine.stopped;
await fetch("/result", { method: "POST", body: JSON.stringify({ width: machine.width, console, why }) });
