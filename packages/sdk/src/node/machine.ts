// Machines in a Node.js program: light machines (Linux programs on the kernel built for WebAssembly), their disks
// files of this computer, the internet through the relay inside the process (or one given), threads as the page's.

import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, relative } from "node:path";
import { Worker } from "node:worker_threads";

import { madeCloudInitFiles } from "@tidemarksh/machine";
import { type Machine as Running, boot, memoryWidth } from "@tidemarksh/user";

import { AGENT_CONFIG } from "../agent-config.ts";
import { HOSTED } from "../assets.ts";
import { Agent, type ExecOptions, type ExecResult } from "../agent.ts";
import { fetchOver } from "../http.ts";
import type { GuestPort, Machine, MachineEvents, MachineOptions, MachineState, TerminalLike } from "../types.ts";
import { makeDisk } from "./image.ts";

/** Where this repository's build puts the modules and kernels, as the VM app serves them. */
const BUILT = new URL("../../../../apps/vm/public/", import.meta.url).pathname;

/** The directory a light kind's files are in: `assets`; else the hosted ones of the package's version, fetched once
 *  into ~/.cache/tidemark/assets; else (from the repository's sources) the VM app's build here. */
export async function assetsDir(assets: string | undefined, isa: string): Promise<string> {
  if (assets !== undefined) return assets;
  if (HOSTED === undefined) return BUILT;
  const dir = join(homedir(), ".cache", "tidemark", "assets", new URL(HOSTED).pathname);
  for (const file of Object.values(lightFiles(dir, isa))) {
    if (existsSync(file)) continue;
    const url = new URL(relative(dir, file), HOSTED);
    const r = await fetch(url);
    if (!r.ok) throw new Error(`${url.href}: ${r.status} ${r.statusText}`);
    mkdirSync(dirname(file), { recursive: true });
    // (whole or not at all: a file cut short would be taken as fetched)
    const part = `${file}.${process.pid}.part`;
    writeFileSync(part, new Uint8Array(await r.arrayBuffer()));
    renameSync(part, file);
  }
  return dir;
}

/** The files a light kind runs on, below `assets` (as the VM app serves them). */
export function lightFiles(assets: string, isa: string) {
  const at = (path: string) => join(assets, path);
  return {
    kernel32: at(`user/${isa}/vmlinux.wasm`),
    kernel64: at(`user/${isa}/vmlinux-64.wasm`),
    engine32: at(`engine/${isa}/engine.wasm`),
    engine64: at(`engine/${isa}/engine-64.wasm`),
    devices32: at("user/devices.wasm"),
    devices64: at("user/devices-64.wasm"),
    imageTools: at("x86_64-q35/tidemark.wasm"),
  };
}

/** A program's machine's network: its card's address, and the network (with DHCP, DNS and the gateway at .1). */
export const MAC = "52:54:00:12:34:56";
export const SUBNET = { base: 0x0a00_0200, prefix: 24 };

/** The size of the disk in `file` as the guest sees it: a qcow2 image's (its header says), else the file's. */
export function diskBytes(file: string): number {
  const head = Buffer.alloc(32);
  const fd = openSync(file, "r");
  const n = readSync(fd, head, 0, 32, 0);
  closeSync(fd);
  return n === 32 && head.readUInt32BE(0) === 0x514649fb ? Number(head.readBigUInt64BE(24)) : statSync(file).size;
}

/** A disk image's file: one of this computer's, or one fetched once into ~/.cache/tidemark. */
async function imageFile(source: string | Blob | Uint8Array, scratch: string): Promise<string> {
  if (typeof source !== "string") {
    const file = join(scratch, `image-${crypto.randomUUID()}`);
    writeFileSync(file, source instanceof Blob ? new Uint8Array(await source.arrayBuffer()) : source);
    return file;
  }
  if (!/^https?:/.test(source)) return source;
  const cache = join(homedir(), ".cache/tidemark");
  mkdirSync(cache, { recursive: true });
  const file = join(cache, basename(new URL(source).pathname));
  try {
    statSync(file);
    return file;
  } catch {
    // fetched below
  }
  const response = await fetch(source);
  if (!response.ok) throw new Error(`${source}: ${response.status}`);
  writeFileSync(`${file}.part`, new Uint8Array(await response.arrayBuffer()));
  const { renameSync } = await import("node:fs");
  renameSync(`${file}.part`, file);
  return file;
}

/** A light machine of `options.kind` (`x86_64-light`, `aarch64-light`). Its disks made from images are files that go
 *  when the machine is disposed, but those `keepAt` names; a disk given as `{ saved: path }` is that file. */
export async function createMachine(options: MachineOptions & { name?: string }): Promise<Machine> {
  const isa = /^(x86_64|aarch64)-light$/.exec(options.kind)?.[1];
  if (isa === undefined)
    throw new Error(`${options.kind}: a program runs light machines only (x86_64-light, aarch64-light)`);
  const f = lightFiles(await assetsDir(options.assets, isa), isa);
  const scratch = join(tmpdir(), `tidemark-${process.pid}-${crypto.randomUUID().slice(0, 8)}`);
  mkdirSync(scratch, { recursive: true });
  const disks: { file: string; bytes: number }[] = [];
  for (const [k, d] of (options.disks ?? []).entries()) {
    if (typeof d.image === "object" && "saved" in d.image) {
      disks.push({ file: d.image.saved, bytes: diskBytes(d.image.saved) });
      continue;
    }
    if (d.keepAt !== undefined && existsSync(d.keepAt)) {
      disks.push({ file: d.keepAt, bytes: diskBytes(d.keepAt) });
      continue;
    }
    const file = d.keepAt ?? join(scratch, `disk-${k}.qcow2`);
    mkdirSync(dirname(file), { recursive: true });
    const bytes = await makeDisk(f.imageTools, await imageFile(d.image, scratch), file, (d.sizeGib ?? 0) * 2 ** 30);
    disks.push({ file, bytes });
  }
  const config = { id: crypto.randomUUID(), name: options.name ?? "tidemark" };
  const seed: { name: string; data: Uint8Array }[] = [];
  const ci = options.cloudInit;
  if (ci !== undefined) {
    const made = madeCloudInitFiles(config, {
      user: ci.user ?? "",
      // (cloud-init takes a password as it is, or hashed)
      passwordHash: ci.password ?? null,
      sshKeys: ci.sshKeys ?? [],
      custom: { userData: null, metaData: null, networkConfig: null, vendorData: null },
    });
    const enc = new TextEncoder();
    seed.push({ name: "meta-data", data: enc.encode(ci.metaData ?? made.metaData) });
    seed.push({ name: "user-data", data: enc.encode(ci.userData ?? made.userData + AGENT_CONFIG) });
    if (ci.networkConfig) seed.push({ name: "network-config", data: enc.encode(ci.networkConfig) });
  }
  // (the modules of the memory's width only: a program's machine has no screen)
  const module = (file: string) => new WebAssembly.Module(readFileSync(file));
  const wide = memoryWidth(options.memoryMib ?? 2048, null) === 64;
  const parts = {
    kernel: module(wide ? f.kernel64 : f.kernel32),
    engine: module(wide ? f.engine64 : f.engine32),
    devices: module(wide ? f.devices64 : f.devices32),
  };
  const state =
    options.keepStateAt === undefined
      ? null
      : { memory: join(options.keepStateAt, "memory"), state: join(options.keepStateAt, "state") };
  if (options.keepStateAt !== undefined) mkdirSync(options.keepStateAt, { recursive: true });
  return new NodeMachine(options, parts, disks, seed, state, () => rmSync(scratch, { recursive: true, force: true }));
}

/** Node.js's worker_threads, as the page's threads: each the light machine's script by its name. */
function spawn(script: string) {
  const w = new Worker(new URL("./thread.ts", import.meta.url), { workerData: { script } });
  const t = {
    postMessage: (m: unknown, transfer?: Transferable[]) => w.postMessage(m, transfer as never),
    onmessage: null as ((event: { data: unknown }) => void) | null,
    terminate: () => void w.terminate(),
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  return t;
}

type Listeners = { [E in keyof MachineEvents]: Set<(value: MachineEvents[E]) => void> };

class NodeMachine implements Machine {
  readonly kind: string;
  private current: MachineState = "stopped";
  private running: Running | undefined;
  private agent: Agent | undefined;
  private readonly listeners: Listeners = { state: new Set(), console: new Set(), log: new Set() };
  private readonly typed = new Set<(bytes: Uint8Array) => void>();

  constructor(
    private readonly options: MachineOptions,
    private readonly parts: Pick<Parameters<typeof boot>[0], "kernel" | "engine" | "devices">,
    private readonly disks: { file: string; bytes: number }[],
    private readonly seed: { name: string; data: Uint8Array }[],
    private readonly saved: { memory: string; state: string } | null,
    private readonly cleanUp: () => void,
  ) {
    this.kind = options.kind;
  }

  get state(): MachineState {
    return this.current;
  }

  private set(state: MachineState): void {
    this.current = state;
    for (const l of this.listeners.state) l(state);
  }

  async start(): Promise<void> {
    if (this.running !== undefined) return;
    this.set("starting");
    const encoder = new TextEncoder();
    const relay = this.options.relay ?? "inprocess:";
    const saved = this.saved;
    const restore =
      saved !== null && existsSync(saved.state)
        ? { memory: saved.memory, state: new Uint8Array(readFileSync(saved.state)) }
        : undefined;
    const running = boot({
      ...this.parts,
      mib: this.options.memoryMib ?? 2048,
      cpus: this.options.cpus ?? 2,
      commandLine: "console=hvc0 root=/dev/vda1 ro",
      disks: this.disks,
      seed: this.seed,
      nics: [{ mac: MAC, network: "tidemark" }],
      networks: [{ id: "tidemark", ...SUBNET, services: true, internet: true, leases: new Uint8Array(0) }],
      relay: { url: relay, user: "", password: "" },
      saveTo: saved ?? undefined,
      restore,
      // (the disks go on from the saved moment: the state is not used again)
      restored: () => {
        rmSync(saved!.memory, { force: true });
        rmSync(saved!.state, { force: true });
      },
      spawn,
      console: (text: string) => {
        const bytes = encoder.encode(text);
        for (const l of this.listeners.console) l(bytes);
      },
      log: (text: string) => {
        for (const l of this.listeners.log) l(text);
      },
    } as Parameters<typeof boot>[0]);
    this.running = running;
    this.set("running");
    void running.stopped.then((why) => {
      if (this.running !== running) return;
      this.running = undefined;
      this.agent?.close();
      this.agent = undefined;
      this.set(why === "saved" ? "suspended" : "stopped");
    });
  }

  shutdown(): Promise<void> {
    const running = this.running;
    if (running === undefined) return Promise.resolve();
    running.powerButton();
    return running.stopped.then(() => {});
  }

  stop(): void {
    this.running?.stop();
  }

  pause(): void {
    this.running?.pause();
    if (this.running !== undefined) this.set("paused");
  }

  resume(): void {
    this.running?.resume();
    if (this.running !== undefined) this.set("running");
  }

  /** Save the machine where `keepStateAt` says, and stop it. */
  async suspend(): Promise<void> {
    const running = this.running;
    if (running === undefined) throw new Error("the machine does not run");
    this.set("suspending");
    const r = await running.suspend();
    if (!r.ok) {
      this.set("running");
      throw new Error(`the machine could not be suspended: ${r.why}`);
    }
    await running.stopped;
  }

  attachTerminal(terminal: TerminalLike): () => void {
    const out = (bytes: Uint8Array) => terminal.write(bytes);
    this.listeners.console.add(out);
    const encoder = new TextEncoder();
    const typed = terminal.onData((data) => this.running?.write(encoder.encode(data)));
    return () => {
      this.listeners.console.delete(out);
      typed.dispose();
    };
  }

  attachScreen(): () => void {
    throw new Error("a screen is shown in a page");
  }

  private guest(): Agent {
    const running = this.running;
    if (running === undefined) throw new Error("the machine does not run");
    return (this.agent ??= new Agent({ send: (b) => running.agentSend(b), onData: (l) => running.onAgent(l) }));
  }

  exec(path: string, args?: string[], options?: ExecOptions): Promise<ExecResult> {
    return this.guest().exec(path, args, options);
  }

  readFile(path: string): Promise<Uint8Array> {
    return this.guest().readFile(path);
  }

  writeFile(path: string, data: Uint8Array | string): Promise<void> {
    return this.guest().writeFile(path, data);
  }

  port(number: number): GuestPort {
    return {
      fetch: async (path, init) => {
        if (this.running === undefined) throw new Error("the machine does not run");
        return fetchOver(await this.running.connect(number), number, path, init);
      },
      connect: () => {
        if (this.running === undefined) return Promise.reject(new Error("the machine does not run"));
        return this.running.connect(number);
      },
    };
  }

  on<E extends keyof MachineEvents>(event: E, listener: (value: MachineEvents[E]) => void): () => void {
    const set = this.listeners[event] as Set<(value: MachineEvents[E]) => void>;
    set.add(listener);
    return () => set.delete(listener);
  }

  dispose(): void {
    this.agent?.close();
    this.running?.stop();
    this.running = undefined;
    this.cleanUp();
  }
}
