// Boots the program product (packages/user) in Node.js and prints its console, then why it stopped.
// `node --import ./tests/user/ts-loader.mjs tests/user/boot.mjs <machine.json>`, the machine described by the JSON:
//   kernels, engines, devices: the directories of the kernels, the engine's modules and the devices' modules
//   mib: the guest's memory; cpus (default 1); commandLine; nics ([{ mac, network }]), networks ([{ id, base, prefix,
//   services, internet }]) and relay ({ url, user, password }), as the system product's machine takes them; initramfs (a file); disks: [{ file, bytes }]; seed: [{ name, file }]
//   script: what to type, each step { wait, type } (wait for the text on the console, then type), in order; or a
//   button to press, { wait, button: "power" | "ctrl-alt-del" }; or { wait, suspend: true }: save the machine's state; or { wait, pause: ms }: pause the machine for that long; or { wait, keys: [[bytes, len], ...] }: keys
//   on the keyboard (scan code set 1); screen: { threeD } gives the machine a screen, whose mode is printed
//   (to saveTo: { memory, state }, two files) and stop; restore: { memory, state }, a saved machine to go on from
//   until: a text on the console after which the machine is stopped (none: until it stops itself)
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Worker } from "node:worker_threads";
import { boot, memoryWidth } from "../../packages/user/src/index.ts";

const machine = JSON.parse(readFileSync(process.argv[2], "utf8"));
const module = (dir, name) => new WebAssembly.Module(readFileSync(join(dir, name)));

// Node.js's worker_threads, as the page's threads (Web Workers): each script by its name (packages/user/src/<name>.ts)
const spawn = (script) => {
  const w = new Worker(new URL(`../../packages/user/src/${script}.ts`, import.meta.url));
  const t = {
    postMessage: (m, transfer) => w.postMessage(m, transfer),
    onmessage: null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  w.on("error", (e) => process.stdout.write(`\n[host] a thread failed: ${e.stack}\n`));
  return t;
};

let seen = "";
const script = [...(machine.script ?? [])];
let typeOn = null;
let buttons = null;
let suspendOn = null;
let pauseOn = null;
let keyOn = null;
const steps = () => {
  while (script.length > 0 && seen.includes(script[0].wait)) {
    const step = script.shift();
    // (from what follows the text: a later step waits for a later line)
    seen = seen.slice(seen.indexOf(step.wait) + step.wait.length);
    if (step.type) typeOn?.(step.type);
    if (step.button) buttons?.[step.button]();
    if (step.suspend) void suspendOn?.().then((r) => process.stdout.write(`\n[host] suspend: ${JSON.stringify(r)}\n`));
    // (keys: each [scan code set 1 bytes as one number, their number])
    for (const [bytes, len] of step.keys ?? []) keyOn?.(bytes, len);
    if (step.pause) {
      pauseOn?.pause();
      process.stdout.write(`\n[host] paused for ${step.pause} ms\n`);
      setTimeout(() => pauseOn?.resume(), step.pause);
    }
  }
  if (machine.until && seen.includes(machine.until)) {
    process.stdout.write(`\n[host] the machine stopped: "${machine.until}" was on the console\n`);
    process.exit(0);
  }
};

// (the modules of the memory's width)
const w = memoryWidth(machine.mib, machine.screen ?? null) === 64 ? "-64" : "";
const m = boot({
  kernel: module(machine.kernels, `vmlinux${w}.wasm`),
  engine: module(machine.engines, `engine${w}.wasm`),
  devices: module(machine.devices, `devices${w}.wasm`),
  mib: machine.mib,
  cpus: machine.cpus ?? 1,
  nics: machine.nics ?? [],
  networks: (machine.networks ?? []).map((n) => ({ ...n, leases: new Uint8Array(0) })),
  relay: machine.relay ?? null,
  linked: (link) => console.log(`[host] relay: ${JSON.stringify(link)}`),
  saveTo: machine.saveTo,
  restore: machine.restore ? { memory: machine.restore.memory, state: readFileSync(machine.restore.state) } : undefined,
  commandLine: machine.commandLine ?? "",
  initramfs: machine.initramfs ? readFileSync(machine.initramfs) : undefined,
  disks: machine.disks ?? [],
  cds: machine.cds ?? [],
  screen: machine.screen ?? null,
  // (what the screen shows, when it changes: its mode)
  shown: ({ devices, at }) => {
    let last = "";
    setInterval(() => {
      const w = new Uint32Array(devices.buffer, at, 17);
      const mode = w[1] !== 0 ? `${w[2]}x${w[3]}` : "off";
      if (mode !== last) process.stdout.write(`\n[host] screen: ${mode}\n`);
      last = mode;
    }, 200).unref();
  },
  seed: (machine.seed ?? []).map((f) => ({ name: f.name, data: readFileSync(f.file) })),
  spawn,
  console: (text) => {
    process.stdout.write(text);
    seen += text;
    steps();
  },
  // (on stderr: stdout is the console, whose lines a log line written in the middle would break)
  log: (text) => process.stderr.write(`[host] ${text}\n`),
});
typeOn = m.type;
buttons = { power: m.powerButton, "ctrl-alt-del": m.ctrlAltDel };
suspendOn = m.suspend;
pauseOn = { pause: m.pause, resume: m.resume };
keyOn = m.key;
process.stdout.write(`[host] a ${m.width}-bit memory of ${machine.mib} MiB\n`);
process.stdout.write(`\n[host] the machine stopped: ${await m.stopped}\n`);
process.exit(0);
