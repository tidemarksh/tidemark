// The SDK's machines: made from what the program gives (a kind, disks from images or files at places, CD/DVD images,
// cloud-init, the network), run on the kind's modules, the same way in a page and in a Node.js program (the platform
// says what differs). Nothing is kept for the program beyond the places it names: a disk at `at` goes on from what is
// there, a saved machine is the snapshot `suspend()` returns.

import {
  type FileAt,
  type ImageBelow,
  type ImagePlace,
  type Machine as Running,
  type MachinePlaces,
  type RelayLink,
  type RelaySettings,
  type VmConfig,
  attachScreen,
  madeCloudInitFiles,
  newVmConfig,
  parseSubnet,
} from "@tidemarksh/machine";
import { type Tools, growImage, hashPassword, importImage, makeDiskOver } from "@tidemarksh/system";

import { AGENT_CONFIG } from "./agent-config.ts";
import { Agent, type ExecOptions, type ExecResult } from "./agent.ts";
import { fetchOver } from "./http.ts";
import { openAssets } from "./kinds.ts";
import type { Platform } from "./platform.ts";
import type {
  DiskOption,
  GuestPort,
  ImageSource,
  Machine,
  MachineEvents,
  MachineOptions,
  MachineState,
  NetworkOptions,
  Snapshot,
  TerminalLike,
} from "./types.ts";

const GIB = 2 ** 30;
const encoder = new TextEncoder();

/** A program's machine's network card, when the program names none. */
export const MAC = "52:54:00:12:34:56";
export const SUBNET = "10.0.2.0/24";

const isPlace = (x: unknown): x is FileAt =>
  typeof x === "object" && x !== null && ((x as FileAt).kind === "opfs" || (x as FileAt).kind === "file");

/** An image to make disks from or to put in a drive: its file, the name a disk over it gives it, and its size (as a
 *  disk: a qcow2 image's header says; else the file's). `remote`: read from its URL as it is read. */
interface Image {
  file: FileAt;
  name: string;
  qcow2: boolean;
  bytes: number;
  remote?: { url: string; size: number; fetched: FileAt };
}

/** The qcow2 image's size as a disk, from its first 32 bytes; undefined: not a qcow2 image. */
function qcow2Size(head: Uint8Array): number | undefined {
  if (head.length < 32) return undefined;
  const view = new DataView(head.buffer, head.byteOffset, head.byteLength);
  return view.getUint32(0) === 0x514649fb ? Number(view.getBigUint64(24)) : undefined;
}

/** A name for what is at `url`: kept images are named by it. */
async function nameOf(url: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", encoder.encode(url)));
  const tail = /\.[a-z0-9]{1,8}$/i.exec(new URL(url, "file:///").pathname)?.[0] ?? "";
  return Array.from(digest.subarray(0, 12), (b) => b.toString(16).padStart(2, "0")).join("") + tail;
}

/** A machine made from `options` on `platform`. */
export async function makeMachine(platform: Platform, options: MachineOptions): Promise<Machine> {
  const own = options.assets === undefined;
  const assets = await openAssets(options.assets ?? platform.assetsBase(), platform, own);
  const kind = [...assets.lightKinds, ...assets.kinds].find((k) => k.kind === options.kind);
  if (kind === undefined) throw new Error(`no machine kind ${options.kind} is served at ${assets.base}`);
  const id = options.uuid ?? crypto.randomUUID();
  const threads = platform.threads;
  const tools: Tools = threads
    ? {
        wasm: await WebAssembly.compile((await platform.bytes(assets.toolsWasm)) as BufferSource),
        thread: () => threads.tools(),
      }
    : assets.toolsWasm;
  const net = options.net === undefined ? platform.net : options.net;
  const relay: RelaySettings | null =
    net === null
      ? null
      : "relay" in net
        ? { url: net.relay, user: net.user ?? "", password: net.password ?? "" }
        : { url: "inprocess:", user: "", password: "" };

  /** The image `source` is (`name`: what a disk over it calls it when `source` names nothing). */
  const imageOf = async (source: ImageSource, lazy: boolean, name: string): Promise<Image> => {
    let file: FileAt;
    let remote: Image["remote"];
    if (typeof source === "string" && (!platform.paths || /^https?:/i.test(source))) {
      // (a page's string is a URL; a program's, a URL or a path of its file system)
      const url = typeof location === "undefined" ? source : new URL(source, location.href).href;
      name = await nameOf(url);
      file = platform.cache(name);
      if (lazy && typeof XMLHttpRequest !== "undefined") {
        // Single Range GET returns both the 32-byte qcow2 header and total size via Content-Range (saves 1 RTT vs HEAD+GET).
        const [first, hasFile] = await Promise.all([
          fetch(url, { headers: { Range: "bytes=0-31" } }),
          platform.exists(file),
        ]);
        const cr = first.headers.get("Content-Range");
        let size = cr ? Number(/\/(\d+)$/.exec(cr)?.[1] ?? 0) : Number(first.headers.get("Content-Length") ?? 0);
        if (!first.ok || !(size > 0)) {
          const head = await fetch(url, { method: "HEAD" });
          size = Number(head.headers.get("Content-Length"));
          if (!head.ok || !(size > 0)) throw new Error(`${url}: its size is not known (${head.status})`);
        }
        remote = { url, size, fetched: platform.cache(`${name}.fetched`) };
        if (!hasFile) await platform.write(file, new Uint8Array(0));
        const bytes = qcow2Size(new Uint8Array(await first.arrayBuffer()));
        if (bytes === undefined) throw new Error(`${url}: an image read as it is read is a qcow2 image`);
        return { file, name, qcow2: true, bytes, remote };
      }
      if (!(await platform.exists(file))) {
        await platform.fetchTo(url, file, net !== null && "relay" in net ? net.relay : null, assets.downloadWasm);
      }
    } else if (typeof source === "string") {
      file = { kind: "file", path: source };
    } else if (isPlace(source)) {
      file = source;
    } else {
      file = platform.scratch(id, name);
      await platform.write(file, source instanceof Blob ? source : new Uint8Array(source));
    }
    const size = qcow2Size(await platform.head(file, 32));
    return { file, name, qcow2: size !== undefined, bytes: size ?? (await platform.size(file)) };
  };

  /** A disk's size as the guest sees it. */
  const sizeOf = async (at: FileAt) => qcow2Size(await platform.head(at, 32)) ?? (await platform.size(at));

  const disks: ImagePlace[] = [];
  const below: ImageBelow[] = [];
  for (const [k, d] of (options.disks ?? ([] as DiskOption[])).entries()) {
    if (isPlace(d)) {
      disks.push({ file: d, bytes: await sizeOf(d) });
      continue;
    }
    if ("file" in d) {
      // (a disk file over images, which it names)
      for (const o of d.over ?? []) {
        if (!below.some((b) => b.name === o.name)) {
          const bytes = o.remote?.size ?? (await sizeOf(o.file));
          below.push({ name: o.name, file: o.file, bytes, ...(o.remote ? { remote: o.remote } : {}) });
        }
      }
      disks.push({ file: d.file, bytes: await sizeOf(d.file) });
      continue;
    }
    const at = d.at ?? platform.scratch(id, `disk-${k}.qcow2`);
    const image = await imageOf(d.image, d.lazy ?? false, `image-${k}`);
    if (image.qcow2) {
      // (a disk over the image, which stays as it is: for the next machine, and the next time)
      if (!below.some((b) => b.name === image.name)) {
        below.push({
          name: image.name,
          file: image.file,
          bytes: image.bytes,
          ...(image.remote ? { remote: image.remote } : {}),
        });
      }
      if (!(await platform.exists(at))) await makeDiskOver(tools, at, image.bytes, image.name);
    } else if (!(await platform.exists(at))) {
      await importImage(tools, image.file, at);
    }
    let bytes = await sizeOf(at);
    const want = (d.sizeGib ?? 0) * GIB;
    if (want > bytes) {
      await growImage(tools, at, want);
      bytes = want;
    }
    disks.push({ file: at, bytes });
  }
  const cds: (ImagePlace | null)[] = [];
  for (const [k, c] of (options.cds ?? []).entries()) {
    if (c === null) {
      cds.push(null);
      continue;
    }
    const image = await imageOf(c, false, `cd-${k}`);
    cds.push({ file: image.file, bytes: await platform.size(image.file) });
  }
  // (a kernel booted directly, and its initial RAM disk)
  const boot = options.kernelBoot;
  const bootImages =
    boot === undefined
      ? null
      : {
          kernel: await imageOf(boot.kernel, false, "kernel"),
          initrd: boot.initrd ? await imageOf(boot.initrd, false, "initrd") : null,
        };

  // the networks: the cards' (the program's), or one card on a network of the machine's own
  const networks: NetworkOptions[] = [];
  const ownCard = { mac: options.nic?.mac ?? MAC, network: { id: `net-${id}`, subnet: options.nic?.subnet ?? SUBNET } };
  const nics = (options.nics ?? [ownCard]).map((nic) => {
    if (!networks.some((n) => n.id === nic.network.id)) networks.push(nic.network);
    return { network: nic.network.id, mac: nic.mac };
  });
  const leases = new Map(networks.map((n) => [n.id, n.leases ?? new Uint8Array(0)]));
  const made = newVmConfig(id, options.hostname ?? `${options.kind} ${id.slice(0, 8)}`, kind);
  let config: VmConfig = {
    ...made,
    firmware: options.firmware ?? made.firmware,
    cpu: {
      model: kind.light ? "" : (options.cpuModel ?? kind.cpuModel),
      features: options.cpuFeatures ?? [],
      count: options.cpus ?? 2,
    },
    memoryMib: options.memoryMib ?? 2048,
    disks: disks.map((_, k) => `disk-${k}`),
    cdroms: kind.light ? [] : cds.map((c, k) => (c === null ? null : `cd-${k}`)),
    nics,
    display: options.screen ? "screen" : "terminal",
    screenDevice: options.screen ?? "vga",
    kernelBoot:
      boot !== undefined
        ? { kernel: "kernel", initrd: boot.initrd ? "initrd" : null, cmdline: boot.cmdline ?? options.cmdline ?? "" }
        : kind.light && options.cmdline !== undefined
          ? // (a light machine boots its own kernel: this is only its command line)
            { kernel: "", initrd: null, cmdline: options.cmdline }
          : null,
    fwCfg: options.fwCfg ?? [],
    smbiosStrings: options.smbiosStrings ?? [],
    bootOrder: options.bootOrder ?? made.bootOrder,
  };
  const ci = options.cloudInit;
  if (ci !== undefined) {
    const cloudInit = {
      user: ci.user ?? "",
      passwordHash: ci.passwordHash ?? (ci.password ? await hashPassword(tools, ci.password) : null),
      sshKeys: ci.sshKeys ?? [],
      custom: {
        userData: ci.userData ?? null,
        metaData: ci.metaData ?? null,
        networkConfig: ci.networkConfig ?? null,
        vendorData: ci.vendorData ?? null,
      },
    };
    // (the guest agent is what runs commands and moves files: a seed made from the fields installs it)
    if (cloudInit.custom.userData === null && ci.agent !== false) {
      cloudInit.custom.userData = madeCloudInitFiles(config, cloudInit).userData + AGENT_CONFIG;
    }
    config = { ...config, cloudInit };
  }

  let restore = options.restore;
  const restored = new Set<() => void>();
  // (a VirGL GPU's renderer's contents beside the memory)
  const memoryAt = options.saveAt ?? platform.scratch(id, "memory");
  const saveAt = {
    memory: memoryAt,
    state: platform.scratch(id, "state"),
    gpu: { ...memoryAt, path: `${memoryAt.path}.gpu` },
  };
  const varsAt = options.varsAt ?? platform.scratch(id, "vars");
  const places: MachinePlaces = {
    drives: async () => ({ disks, below, cds }),
    async bootFiles() {
      if (bootImages === null) throw new Error("the machine boots no kernel directly");
      return {
        kernel: await platform.read(bootImages.kernel.file),
        initrd: bootImages.initrd === null ? null : await platform.read(bootImages.initrd.file),
      };
    },
    async variables(empty) {
      if (!(await platform.exists(varsAt))) await platform.write(varsAt, empty);
      const bytes = await platform.read(varsAt);
      // (the firmware finds its store at a place that follows from its size: a store of another size is not used)
      if (bytes.length !== empty.length) {
        throw new Error(
          `the firmware's variables (${bytes.length} bytes) do not fit its store (${empty.length} bytes)`,
        );
      }
      return { at: varsAt, bytes };
    },
    saveAt,
    savedState: async () => restore ?? null,
    saved: async () => {},
    resumed: async () => {
      restore = undefined;
      for (const l of restored) l();
    },
    networks: async (ids) =>
      ids.map((n) => {
        const network = networks.find((o) => o.id === n);
        if (network === undefined) throw new Error(`a card is plugged into a network not given (${n})`);
        const subnet = parseSubnet(network.subnet);
        if (subnet === undefined) throw new Error(`${network.subnet} is not a subnet`);
        return {
          id: n,
          base: subnet.base,
          prefix: subnet.prefix,
          services: network.services ?? true,
          internet: network.internet ?? net !== null,
          leases: leases.get(n) ?? new Uint8Array(0),
        };
      }),
    keepLeases: (n, l) => {
      leases.set(n, l);
      networks.find((o) => o.id === n)?.keepLeases?.(l);
    },
  };
  const running = assets.run(config, { places: () => places, relay: () => relay });
  return new SdkMachine(options.kind, running, config, platform, id, saveAt, restored);
}

class SdkMachine implements Machine {
  private agent: Agent | undefined;

  constructor(
    readonly kind: string,
    private readonly running: Running,
    private readonly config: VmConfig,
    private readonly platform: Platform,
    private readonly id: string,
    private readonly saveAt: { memory: FileAt; state: FileAt; gpu: FileAt },
    private readonly restored: Set<() => void>,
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

  /** Settles once the machine is saved and has stopped. */
  async suspend(): Promise<Snapshot> {
    const stopped = new Promise<void>((resolve, reject) => {
      const off = this.running.onState((state) => {
        if (state === "suspended") {
          off();
          resolve();
        } else if (state === "error" || state === "running") {
          off();
          reject(new Error("the machine could not be suspended (its log says why)"));
        }
      });
    });
    await this.running.suspend();
    await stopped;
    return { state: await this.platform.read(this.saveAt.state), memory: this.saveAt.memory, gpu: this.saveAt.gpu };
  }

  reset(): void {
    this.running.reset();
  }

  ctrlAltDel(): void {
    this.running.sendCtrlAltDel();
  }

  get relay(): RelayLink | null {
    return this.running.relayLink;
  }

  requestScreenSize(width: number, height: number): void {
    this.running.display.requestSize(width, height);
  }

  screenshot(): Promise<Blob> {
    return this.running.display.screenshot();
  }

  resizeTerminal(columns: number, rows: number): void {
    this.running.console.resize(columns, rows);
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
    if (typeof document === "undefined") throw new Error("a screen is shown in a page");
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
      udp: () => this.running.connectUdp(number),
    };
  }

  on<E extends keyof MachineEvents>(event: E, listener: (value: MachineEvents[E]) => void): () => void {
    const l = listener as (value: unknown) => void;
    if (event === "state") return this.running.onState(l);
    if (event === "console") return this.running.console.onOutput(l);
    if (event === "relay") return this.running.onRelayLink(l);
    if (event === "restored") {
      const on = () => l(true);
      this.restored.add(on);
      return () => this.restored.delete(on);
    }
    return this.running.onLog(l);
  }

  dispose(): void {
    this.agent?.close();
    this.running.dispose();
    // (the machine's own files: its scratch disks, and a snapshot saved where the program named no place)
    void this.platform.removeScratch(this.id);
  }
}
