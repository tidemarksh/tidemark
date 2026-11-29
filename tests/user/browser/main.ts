// The page of the browser's check (run.mjs): boots the program product's kernel (packages/user) with Web Workers, and
// sends the console and why the machine stopped to the server.
import { boot, memoryWidth } from "../../../packages/user/src/index.ts";

const bytes = async (path: string) => new Uint8Array(await (await fetch(path)).arrayBuffer());
const params = new URLSearchParams(location.search);
let console = "";
const mib = Number(params.get("mib") ?? "256");
// (the modules of the memory's width)
const w = memoryWidth(mib, null) === 64 ? "-64" : "";
const machine = boot({
  kernel: await WebAssembly.compile(await bytes(`/kernel/vmlinux${w}.wasm`)),
  engine: await WebAssembly.compile(await bytes(`/engine/engine${w}.wasm`)),
  devices: await WebAssembly.compile(await bytes(`/user/devices${w}.wasm`)),
  mib,
  commandLine: params.get("cmdline") ?? "console=hvc0",
  initramfs: await bytes("/initramfs.cpio"),
  console: (text) => {
    console += text;
  },
  log: (text) => {
    console += `[host] ${text}\n`;
  },
});
const why = await machine.stopped;
await fetch("/result", { method: "POST", body: JSON.stringify({ width: machine.width, console, why }) });
