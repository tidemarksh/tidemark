// Machines in a page: made from what the program gives (a kind, disks from URLs or files, cloud-init), kept in the
// browser's storage (OPFS) as the app keeps its own, run in the page's workers.

import {
  type Machine as Running,
  type VmConfig,
  VmStore,
  attachScreen,
  downloadThroughRelay,
  kindFiles,
  lightFiles,
  loadLightKinds,
  loadMachineKinds,
  machineFiles,
  madeCloudInitFiles,
  newMac,
  newVmConfig,
  writeRelaySettings,
  type LightFiles,
  type MachineKind,
  SUSPEND_FILES,
  newNetworkConfig,
  type VmLock,
  waitVmLock,
} from "@tidemarksh/machine";
import { createMachine as createSystemMachine, diskFromImage, diskOver, hashPassword } from "@tidemarksh/system";
import { memoryWidth } from "@tidemarksh/user";
import { UserMachine } from "@tidemarksh/user/machine";

import { AGENT_CONFIG } from "./agent-config.ts";
import { Agent, type ExecOptions, type ExecResult } from "./agent.ts";
import { fetchOver } from "./http.ts";
import { PACKAGED, jsdelivr, kernelPackage } from "./assets.ts";
import type {
  DiskSource,
  GuestPort,
  Machine,
  MachineEvents,
  MachineOptions,
  MachineState,
  PreparedOptions,
  TerminalLike,
} from "./types.ts";

const GIB = 2 ** 30;
const encoder = new TextEncoder();

/** Where the kinds' modules, firmware and kernels are: `assets`; in the npm package, jsDelivr's copy of its version;
 *  from the repository's sources, the page's own site. */
function modulesBase(assets: string | undefined): string {
  if (assets !== undefined) return assets;
  if (PACKAGED !== undefined) return `${jsdelivr("@tidemarksh/sdk", PACKAGED)}modules/`;
  return new URL("./", location.href).href;
}

/** The files a light kind runs on: below `base`, but (`assets` not given, in the npm package) its kernels in the
 *  package of their own. */
function lightFilesOf(base: string, kind: MachineKind, own: boolean): LightFiles {
  const f = lightFiles(base, kind);
  if (!own || PACKAGED === undefined) return f;
  const k = jsdelivr(kernelPackage(kind.isa), PACKAGED);
  return { ...f, kernel32: `${k}vmlinux.wasm`, kernel64: `${k}vmlinux-64.wasm` };
}

/** Make a machine, kept in this browser's storage; a machine of `options.name` kept before is that machine again (its
 *  disks as it left them: a page that loads again goes on with it). `options.assets` is where the kinds' modules,
 *  firmware and kernels are served, in the layout of the build's target/modules (by default, in the npm package,
 *  jsDelivr's copy of its version). */
export async function createMachine(options: (MachineOptions & { name?: string }) | PreparedOptions): Promise<Machine> {
  const base = modulesBase(options.assets);
  const own = options.assets === undefined;
  const [kinds, lightKinds] = await Promise.all([loadMachineKinds(base), loadLightKinds(base)]);
  if ("prepared" in options) return prepared(options, base, own, kinds, lightKinds);
  const kind = [...lightKinds, ...kinds].find((k) => k.kind === options.kind);
  if (kind === undefined) throw new Error(`no machine kind ${options.kind} is served at ${base}`);
  // (the disk tools are in every machine's module: the first kind's)
  const tools = kindFiles(base, kinds[0]).wasm;
  const relay = options.relay ? { url: options.relay, user: "", password: "" } : null;
  if (relay !== null) writeRelaySettings(relay);
  const store = await VmStore.open();
  const make = async (config: VmConfig) => {
    const lock = await lockOf(config.id);
    const running = kind.light
      ? new UserMachine(config, lightFilesOf(base, kind, own), store)
      : createSystemMachine(config, { files: machineFiles(base, kinds), store });
    return new PageMachine(options.kind, running, config, lock);
  };
  if (options.name !== undefined) {
    const kept = (await store.listVms()).find((vm) => vm.config.name === options.name);
    if (kept !== undefined) return make(kept.config);
  }
  const id = crypto.randomUUID();
  const name = options.name ?? `${options.kind} ${id.slice(0, 8)}`;

  const keep = async (source: DiskSource, as: "cloud" | "iso", label: string): Promise<string> => {
    if (typeof source === "object" && "saved" in source) return source.saved;
    if (typeof source === "string") {
      // (an image fetched before from the same URL is used again: a cloud image is hundreds of megabytes)
      const kept = (await store.listImages()).find(
        (i) => i.kind === as && i.source.type === "url" && i.source.url === source,
      );
      if (kept !== undefined) return kept.id;
      // (an image of this page's own site is fetched directly; another site's through the relay, which needs no CORS)
      const url = new URL(source, location.href);
      const image =
        relay !== null && url.origin !== location.origin
          ? await downloadThroughRelay(store, `${base}tidemark-download.wasm`, relay, as, source, () => {})
          : await store.importImage(as, { url: url.href });
      return image.id;
    }
    const file = source instanceof Blob ? source : new Blob([source as BlobPart]);
    return (await store.importImage(as, { file: new File([file], label) })).id;
  };
  const disks: string[] = [];
  for (const [k, d] of (options.disks ?? []).entries()) {
    const image = await keep(d.image, "cloud", `${name} image ${k}`);
    const disk = await diskFromImage(store, tools, image, `${name} disk ${k}`, (d.sizeGib ?? 0) * GIB, () => {});
    disks.push(disk.id);
  }
  const cds: string[] = [];
  for (const [k, c] of (options.cds ?? []).entries()) cds.push(await keep(c, "iso", `${name} cd ${k}`));

  // (the machine's network goes out to the internet when there is a relay)
  let network = await store.ensureDefaultNetwork();
  if (relay !== null && !network.internet) {
    network = { ...network, internet: true };
    await store.updateNetwork(network);
  }
  let config: VmConfig = {
    ...newVmConfig(id, name, kind),
    cpu: { model: kind.light ? "" : (options.cpuModel ?? kind.cpuModel), features: [], count: options.cpus ?? 2 },
    memoryMib: options.memoryMib ?? 2048,
    disks,
    cdroms: kind.light ? [] : cds,
    nics: [{ network: network.id, mac: newMac([]) }],
    display: options.screen ? "screen" : "terminal",
    screenDevice: options.screen ?? "vga",
  };
  const ci = options.cloudInit;
  if (ci !== undefined) {
    const cloudInit = {
      user: ci.user ?? "",
      passwordHash: ci.password ? await hashPassword(tools, ci.password) : null,
      sshKeys: ci.sshKeys ?? [],
      custom: {
        userData: ci.userData ?? null,
        metaData: ci.metaData ?? null,
        networkConfig: ci.networkConfig ?? null,
        vendorData: null,
      },
    };
    // (the guest agent is what runs commands and moves files: a seed made from the fields installs it)
    if (cloudInit.custom.userData === null) {
      cloudInit.custom.userData = madeCloudInitFiles(config, cloudInit).userData + AGENT_CONFIG;
    }
    config = { ...config, cloudInit };
  }
  await store.createVm(config);
  return make(config);
}

/** What a prepared machine's machine.json says (`tidemark prepare`). */
interface PreparedMachine {
  version: 1;
  kind: string;
  cpus: number;
  memoryMib: number;
  mac: string;
  subnet: string;
  disk: { file: string; bytes: number };
  memory: string;
  state: string;
  modules: string;
}

/** The SHA-256 of the kernel and the devices' module a machine of `mib` MiB runs on (those of its memory's width;
 *  a prepared machine has no screen), one after the other, as machine.json names them. */
async function modulesDigest(files: LightFiles, mib: number): Promise<string> {
  const wide = memoryWidth(mib, null) === 64;
  const parts = await Promise.all(
    (wide ? [files.kernel64, files.devices64] : [files.kernel32, files.devices32]).map(
      async (url) => new Uint8Array(await (await fetch(url)).arrayBuffer()),
    ),
  );
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    all.set(p, at);
    at += p.length;
  }
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", all));
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** The machine's lock while this page has it (as the VM app's tab holds it): a page that was just closed or loaded
 *  again lets go of it in a moment. */
async function lockOf(id: string): Promise<VmLock> {
  const lock = await waitVmLock(id, 10_000);
  if (lock === undefined) throw new Error("the machine is open in another tab");
  return lock;
}

/** Do `change` to files a page that was just closed or loaded again may still have open: the browser closes its
 *  threads' files a moment after it lets go of the machine's lock. Tried again for at most 10 s. */
async function whenClosed(change: () => Promise<void>): Promise<void> {
  for (let waited = 0; ; waited += 250) {
    try {
      await change();
      return;
    } catch (e) {
      if (!(e instanceof DOMException && e.name === "NoModificationAllowedError") || waited >= 10_000) throw e;
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
  }
}

/** A prepared machine's files of its own: its machine.json, its memory and devices' state as they were prepared
 *  (copied to the saved state each time it is made ready), and the id of its disk as it was prepared (the image as it
 *  came, which its disk is over). */
const PREPARED = {
  machine: "prepared-machine.json",
  memory: "prepared-memory",
  state: "prepared-state",
  disk: "prepared-disk",
} as const;

/**
 * A prepared machine, made as its machine.json says, ready to resume where it was prepared: each time, its disk a new
 * one over the disk as it was prepared (which stays as it is), and its saved state copied from what was prepared
 * (nothing is fetched or converted again). A machine.json that changed since (prepared again) makes it anew.
 */
async function prepared(
  options: PreparedOptions,
  base: string,
  own: boolean,
  kinds: MachineKind[],
  lightKinds: MachineKind[],
): Promise<Machine> {
  const at = new URL(options.prepared.endsWith("/") ? options.prepared : `${options.prepared}/`, location.href);
  const said = await (await fetch(new URL("machine.json", at))).text();
  const m = JSON.parse(said) as PreparedMachine;
  if (m.version !== 1) throw new Error(`a prepared machine of version ${String(m.version)}`);
  const kind = lightKinds.find((k) => k.kind === m.kind);
  if (kind === undefined) throw new Error(`no machine kind ${m.kind} is served at ${base}`);
  const files = lightFilesOf(base, kind, own);
  if ((await modulesDigest(files, m.memoryMib)) !== m.modules) {
    throw new Error(
      "the prepared machine was made with other modules than those served here: it resumes only on the kernel and devices it was saved on (tidemark prepare makes it again)",
    );
  }
  const store = await VmStore.open();
  const tools = kindFiles(base, kinds[0]).wasm;
  const name = options.name ?? `prepared ${m.kind}`;
  const diskUrl = new URL(m.disk.file, at).href;
  const relay = options.relay ? { url: options.relay, user: "", password: "" } : null;
  if (relay !== null) writeRelaySettings(relay);
  const ready = async (config: VmConfig, prepared: string, lock: VmLock) => {
    const disk = await diskOver(store, tools, { id: prepared, sizeBytes: m.disk.bytes }, `${name} disk`);
    const again = { ...config, disks: [disk.id] };
    await store.updateVm(again);
    for (const [from, to] of [
      [PREPARED.state, SUSPEND_FILES.state],
      [PREPARED.memory, SUSPEND_FILES.memory],
    ] as const) {
      await store.writeVmFile(config.id, to, (await store.readVmFile(config.id, from))!.stream());
    }
    await store.markSuspended(config.id);
    return new PageMachine(m.kind, new UserMachine(again, files, store), again, lock);
  };

  const kept = (await store.listVms()).find((vm) => vm.config.name === name);
  if (kept !== undefined) {
    const lock = await lockOf(kept.config.id);
    const was = await (await store.readVmFile(kept.config.id, PREPARED.machine))?.text();
    const preparedDisk = await (await store.readVmFile(kept.config.id, PREPARED.disk))?.text();
    // (its disk as it was left goes: the machine starts from the prepared one)
    const left = { ...kept.config, disks: [] };
    await store.updateVm(left);
    for (const disk of kept.config.disks) await whenClosed(() => store.deleteImage(disk));
    const images = await store.listImages();
    if (was === said && images.some((i) => i.id === preparedDisk)) return ready(left, preparedDisk!, lock);
    // (prepared again since: made anew)
    if (preparedDisk !== undefined) await store.deleteImage(preparedDisk);
    await store.deleteVm(kept.config.id);
    lock.release();
    for (const nic of kept.config.nics) await store.deleteNetwork(nic.network);
  }

  // (the guest's address is of the network it was prepared on: a network of its own, as that one)
  const network = { ...newNetworkConfig(crypto.randomUUID(), name, []), subnet: m.subnet, internet: relay !== null };
  await store.createNetwork(network);
  // (the disk as it was prepared, at its URL, fetched as the machine reads it, or whole from a server that sends no
  // parts of it: the machine's disk is over it)
  const preparedDisk = await store
    .addRemoteImage("cloud", diskUrl)
    .catch(() => store.importImage("cloud", { url: diskUrl }));
  const id = crypto.randomUUID();
  const config: VmConfig = {
    ...newVmConfig(id, name, kind),
    cpu: { model: "", features: [], count: m.cpus },
    memoryMib: m.memoryMib,
    cdroms: [],
    nics: [{ network: network.id, mac: m.mac }],
  };
  await store.createVm(config);
  const lock = await lockOf(id);
  await store.writeVmFile(id, PREPARED.state, new Uint8Array(await (await fetch(new URL(m.state, at))).arrayBuffer()));
  // (gzipped: a server may send it as it is, or say it is gzip-encoded, which the browser undoes itself)
  const memory = await fetch(new URL(m.memory, at));
  const encoded = memory.headers.get("content-encoding")?.includes("gzip") ?? false;
  await store.writeVmFile(
    id,
    PREPARED.memory,
    encoded ? memory.body! : memory.body!.pipeThrough(new DecompressionStream("gzip")),
  );
  await store.writeVmFile(id, PREPARED.disk, new TextEncoder().encode(preparedDisk.id));
  await store.writeVmFile(id, PREPARED.machine, new TextEncoder().encode(said));
  return ready(config, preparedDisk.id, lock);
}

class PageMachine implements Machine {
  private agent: Agent | undefined;

  constructor(
    readonly kind: string,
    private readonly running: Running,
    private readonly config: VmConfig,
    private readonly lock: VmLock,
  ) {}

  get state(): MachineState {
    return this.running.state;
  }

  /** Settles once the machine runs (a light machine's own start settles when it stops). */
  start(): Promise<void> {
    return new Promise((resolve, reject) => {
      const off = this.running.onState((state) => {
        if (state === "running") {
          off();
          resolve();
        } else if (state === "error") {
          off();
          reject(new Error("the machine could not start (its log says why)"));
        }
      });
      this.running.start(this.config).catch((e: unknown) => {
        off();
        reject(e instanceof Error ? e : new Error(String(e)));
      });
    });
  }

  shutdown(): Promise<void> {
    return new Promise((resolve) => {
      const off = this.running.onState((state) => {
        if (state === "stopped" || state === "error") {
          off();
          resolve();
        }
      });
      this.running.powerButton();
    });
  }

  stop(): void {
    this.running.powerOff();
  }

  pause(): void {
    this.running.pause();
  }

  resume(): void {
    this.running.resume();
  }

  suspend(): Promise<void> {
    return this.running.suspend();
  }

  attachTerminal(terminal: TerminalLike): () => void {
    const off = this.running.console.onOutput((bytes) => terminal.write(bytes));
    const typed = terminal.onData((data) => this.running.console.write(encoder.encode(data)));
    if (terminal.cols && terminal.rows) this.running.console.resize(terminal.cols, terminal.rows);
    return () => {
      off();
      typed.dispose();
    };
  }

  attachScreen(canvas: HTMLCanvasElement): () => void {
    return attachScreen(this.running, canvas);
  }

  private guest(): Agent {
    return (this.agent ??= new Agent(this.running.agent));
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
      fetch: async (path, init) => fetchOver(await this.running.connect(number), number, path, init),
      connect: () => this.running.connect(number),
    };
  }

  on<E extends keyof MachineEvents>(event: E, listener: (value: MachineEvents[E]) => void): () => void {
    const l = listener as (value: unknown) => void;
    if (event === "state") return this.running.onState(l);
    if (event === "console") return this.running.console.onOutput(l);
    return this.running.onLog(l);
  }

  dispose(): void {
    this.agent?.close();
    this.running.dispose();
    this.lock.release();
  }
}
