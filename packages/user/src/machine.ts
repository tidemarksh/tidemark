// A machine of the program product as the web UI drives a machine (packages/machine's `Machine`): made from the same
// settings (`VmConfig`) and the same storage (`VmStore`: the images, the networks and their leases) as the system
// product's, started with the program product's kernel for wasm (third_party/linux) instead of firmware. The disks are
// the machine's images in the origin's private file system (raw or qcow2, as the system product imports them), the
// cloud-init seed is made from the settings as the system product's, the network cards are on the same networks and
// the same relay; the console is the kernel's (hvc0) in the page's text terminal.
import {
  type Machine,
  type MachineConsole,
  type AgentPort,
  type MachineDisplay,
  type MachineInput,
  type MachineState,
  type RelayLink,
  type VmConfig,
  type VmStore,
  SUSPEND_FILES,
  cloudInitFiles,
  parseSubnet,
  readRelaySettings,
  type LightFiles,
  type GuestConnection,
  type FileAt,
  opfs,
} from "@tidemarksh/machine";
import { type ScreenSource, ScreenView, scanCodes, startGpu, vulkanOffered } from "@tidemarksh/display";
import { type DiskImage, type Machine as Running, boot, memoryWidth } from "./index.ts";
import type { NetworkStart } from "@tidemarksh/net";

/** The kernel's arguments when the settings give none: its console, and the first disk's first partition as the root
 *  (a cloud image's). */
export const DEFAULT_COMMAND_LINE = "console=hvc0 root=/dev/vda1 ro";

type Listener<T> = (value: T) => void;

class Emitter<T> {
  private readonly listeners = new Set<Listener<T>>();
  on(listener: Listener<T>): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }
  emit(value: T): void {
    for (const listener of this.listeners) listener(value);
  }
}

/** The modules, compiled once for the page. */
const compiled = new Map<string, Promise<WebAssembly.Module>>();

function module(url: string): Promise<WebAssembly.Module> {
  let m = compiled.get(url);
  if (m === undefined) {
    m = (async () => {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`${url}: ${response.status} ${response.statusText}`);
      return WebAssembly.compileStreaming(response);
    })();
    // (a failed fetch is tried again next time)
    m.catch(() => compiled.delete(url));
    compiled.set(url, m);
  }
  return m;
}

export class UserMachine implements Machine {
  private currentState: MachineState = "stopped";
  private readonly states = new Emitter<MachineState>();
  private readonly logs = new Emitter<string>();
  private readonly output = new Emitter<Uint8Array>();
  private readonly links = new Emitter<RelayLink | null>();
  private link: RelayLink | null = null;
  private running: Running | undefined;
  private readonly encoder = new TextEncoder();
  /** what the screen is drawn from while the machine runs (`boot`'s `shown`), and the GPU worker of a VirGL GPU */
  private shown: ScreenSource | undefined;
  private gpu: Worker | undefined;
  private readonly view = new ScreenView(() => (this.running === undefined ? undefined : this.shown));
  /** the keys held down (released when the page loses focus) */
  private readonly down = new Set<string>();

  constructor(
    private config: VmConfig,
    private readonly files: LightFiles,
    private readonly store: VmStore,
  ) {
    (this.display as { present: boolean }).present = config.display === "screen";
    Object.defineProperty(this.display, "absolutePointer", { get: () => this.view.absolutePointer });
  }

  get state(): MachineState {
    return this.currentState;
  }

  onState(listener: (state: MachineState) => void): () => void {
    return this.states.on(listener);
  }

  onLog(listener: (line: string) => void): () => void {
    return this.logs.on(listener);
  }

  get relayLink(): RelayLink | null {
    return this.link;
  }

  onRelayLink(listener: (link: RelayLink | null) => void): () => void {
    return this.links.on(listener);
  }

  private setState(state: MachineState): void {
    this.currentState = state;
    this.logs.emit(`state: ${state}`);
    this.states.emit(state);
  }

  private setLink(link: RelayLink | null): void {
    this.link = link;
    this.links.emit(link);
  }

  async start(config?: VmConfig): Promise<void> {
    if (this.currentState !== "stopped" && this.currentState !== "error" && this.currentState !== "suspended") return;
    if (config !== undefined) this.config = config;
    (this.display as { present: boolean }).present = this.config.display === "screen";
    this.setState("starting");
    try {
      const log = (text: string) => this.logs.emit(text);
      const virgl = this.config.screenDevice === "virgl";
      const screen =
        this.config.display === "screen" ? { threeD: virgl, vulkan: await vulkanOffered(virgl, log) } : null;
      // (the modules of the memory's width only)
      const f = this.files;
      const wide = memoryWidth(this.config.memoryMib, screen) === 64;
      const [kernel, engine, devices] = await Promise.all(
        (wide ? [f.kernel64, f.engine64, f.devices64] : [f.kernel32, f.engine32, f.devices32]).map(module),
      );
      const images = await this.store.listImages();
      const disks = this.config.disks.map((id) => {
        const disk = images.find((image) => image.id === id);
        if (disk === undefined) throw new Error(`the disk (${id}) is no longer in the storage`);
        return { file: opfs(this.store.imageDataPath(disk.id).join("/")), bytes: disk.sizeBytes };
      });
      // the CD/DVD drives, as the system product's
      const cds = this.config.cdroms.map((id) => {
        if (id === null) return null;
        const iso = images.find((image) => image.id === id);
        if (iso === undefined) throw new Error(`the ISO image (${id}) is no longer in the storage`);
        return { file: opfs(this.store.imageDataPath(iso.id).join("/")), bytes: iso.sizeBytes };
      });
      // the images the disks are over, and theirs (by their ids, which the disks name them by)
      const below: (DiskImage & { name: string })[] = [];
      const under = (id: string | undefined) => {
        const image = images.find((i) => i.id === id);
        if (image === undefined || below.some((b) => b.name === image.id)) return;
        below.push({
          name: image.id,
          file: opfs(this.store.imageDataPath(image.id).join("/")),
          bytes: image.sizeBytes,
          ...(image.remote
            ? { remote: { ...image.remote, fetched: opfs(this.store.imageFetchedPath(image.id).join("/")) } }
            : {}),
        });
        under(image.below);
      };
      for (const id of this.config.disks) under(images.find((i) => i.id === id)?.below);
      const networks = await this.networks();
      // a suspended machine goes on from its saved state (as the system product's: SUSPEND_FILES)
      const id = this.config.id;
      const path = (name: string) => opfs(this.store.vmFilePath(id, name).join("/"));
      let restore: { memory: FileAt; state: Uint8Array } | undefined;
      if ((await this.store.getVm(id))?.record.suspendedAt) {
        const state = await this.store.readVmFile(id, SUSPEND_FILES.state);
        if (state === undefined) throw new Error("the machine's saved state is no longer in the storage");
        restore = { memory: path(SUSPEND_FILES.memory), state: new Uint8Array(await state.arrayBuffer()) };
        this.logs.emit("Resuming from the saved state.");
      }
      const relay = readRelaySettings();
      this.setLink(
        this.config.nics.length > 0 && networks.some((n) => n.internet) && relay === null ? { state: "unset" } : null,
      );
      const running = boot({
        kernel,
        engine,
        devices,
        mib: this.config.memoryMib,
        cpus: this.config.cpu.count,
        // (with a screen, the kernel's messages also go to its console, tty0; the terminal stays the main one)
        commandLine:
          this.config.kernelBoot?.cmdline ||
          (this.config.display === "screen" ? `console=tty0 ${DEFAULT_COMMAND_LINE}` : DEFAULT_COMMAND_LINE),
        screen,
        shown: (s) => {
          this.shown = { memory: s.devices, guest: s.guest, at: s.at };
        },
        renderers: (g) => {
          const parts = { memory: g.devices, guest: g.guest, link: g.link, vulkan: g.vulkan };
          this.gpu = startGpu({ ...parts, virgl: this.files.virgl, venus: this.files.venus }, log, (p) =>
            this.view.show(p),
          );
        },
        disks,
        below,
        cds,
        seed: cloudInitFiles(this.config).map((file) => ({ name: file.name, data: this.encoder.encode(file.data) })),
        nics: this.config.nics.map((nic) => ({ mac: nic.mac, network: nic.network })),
        networks,
        relay,
        keep: (network, leases) => void this.store.writeNetworkLeases(network, leases),
        saveTo: { memory: path(SUSPEND_FILES.memory), state: path(SUSPEND_FILES.state) },
        restore,
        // (the saved state is used: a later start begins afresh unless the machine is suspended again)
        restored: () => void this.store.discardSuspended(id),
        linked: (link) => this.setLink(link),
        console: (text) => this.output.emit(this.encoder.encode(text)),
        log: (text) => this.logs.emit(text),
      });
      this.running = running;
      for (const listener of this.agentListeners) running.onAgent(listener);
      this.setState("running");
      const why = await running.stopped;
      if (this.running !== running) return;
      this.running = undefined;
      this.shown = undefined;
      this.gpu?.terminate();
      this.gpu = undefined;
      this.setLink(null);
      this.logs.emit(`The machine stopped: ${why}.`);
      if (why === "saved") {
        await this.store.markSuspended(id);
        this.logs.emit("The machine is suspended: its next start resumes it.");
        this.setState("suspended");
      } else if (why === "the kernel restarted") {
        // (a reboot: the machine starts again, as a PC does)
        this.setState("stopped");
        await this.start();
      } else {
        this.setState(
          why === "stopped" || why === "the kernel powered off" || why === "the kernel halted" ? "stopped" : "error",
        );
      }
    } catch (error) {
      this.logs.emit(`The machine could not start: ${error instanceof Error ? error.message : String(error)}`);
      this.running = undefined;
      this.setState("error");
    }
  }

  /** The networks the machine's cards are plugged into (as the system product's machine finds them). */
  private async networks(): Promise<NetworkStart[]> {
    const configs = (await this.store.listNetworks()).map((summary) => summary.config);
    const ids = [...new Set(this.config.nics.map((nic) => nic.network))];
    return Promise.all(
      ids.map(async (id) => {
        const config = configs.find((network) => network.id === id);
        if (config === undefined) throw new Error(`a network card is plugged into a network that no longer exists`);
        const subnet = parseSubnet(config.subnet);
        if (subnet === undefined) throw new Error(`the network "${config.name}" has no valid subnet`);
        return {
          id,
          base: subnet.base,
          prefix: subnet.prefix,
          services: config.services,
          internet: config.internet,
          leases: await this.store.readNetworkLeases(id),
        };
      }),
    );
  }

  powerButton(): void {
    if (this.running === undefined) return;
    this.setState("stopping");
    this.running.powerButton();
  }

  powerOff(): void {
    this.running?.stop();
  }

  reset(): void {
    const running = this.running;
    if (running === undefined) return;
    // (the machine starts again when it has stopped)
    this.running = undefined;
    running.stop();
    void running.stopped.then(() => {
      this.setState("stopped");
      void this.start();
    });
  }

  /** Pause the running machine: its CPUs hold where they are and its clock stands still (the guest sees no time pass). */
  pause(): void {
    if (this.currentState !== "running" || this.running === undefined) return;
    this.running.pause();
    this.setState("paused");
  }

  resume(): void {
    if (this.currentState !== "paused" || this.running === undefined) return;
    this.running.resume();
    this.setState("running");
  }

  /** Save the machine's state, then stop (it ends suspended: `start`'s wait for it to stop). */
  async suspend(): Promise<void> {
    const running = this.running;
    // (a paused machine goes on for its save: its kernel stops everything itself)
    if (this.currentState === "paused") this.resume();
    if (running === undefined || this.currentState !== "running") return;
    this.setState("suspending");
    const r = await running.suspend();
    if (!r.ok) {
      this.logs.emit(`The machine's state could not be saved: ${r.why}. It goes on.`);
      this.setState("running");
    }
  }

  sendCtrlAltDel(): void {
    this.running?.ctrlAltDel();
  }

  connect(port: number): Promise<GuestConnection> {
    if (this.running === undefined) return Promise.reject(new Error("the machine does not run"));
    return this.running.connect(port);
  }

  readonly agent: AgentPort = {
    send: (bytes) => this.running?.agentSend(bytes),
    onData: (listener) => {
      // (a machine started again is another run: its listener goes to that run too)
      this.agentListeners.add(listener);
      const off = this.running?.onAgent(listener);
      return () => {
        this.agentListeners.delete(listener);
        off?.();
      };
    },
  };
  private readonly agentListeners = new Set<(bytes: Uint8Array) => void>();

  readonly console: MachineConsole = {
    onOutput: (listener) => this.output.on(listener),
    write: (bytes) => this.running?.write(bytes),
    // (the kernel's console, hvc0, has no size)
    resize: () => {},
  };

  /** The screen: a virtio GPU's, drawn as the system product's (the devices' module publishes what it shows). */
  readonly display: MachineDisplay = {
    present: false,
    absolutePointer: true,
    attach: (canvas) => this.view.attach(canvas),
    // (the guest is told the screen prefers this size)
    requestSize: (width, height) => this.running?.preferSize(Math.round(width), Math.round(height)),
    screenshot: () => this.view.screenshot(),
  };

  /** The keyboard and the tablet (virtio input). There is no mouse to move: the tablet takes the pointer's place. */
  readonly input: MachineInput = {
    key: (code, down) => {
      const bytes = scanCodes(code, down);
      if (down) this.down.add(code);
      else this.down.delete(code);
      // (up to 4 bytes an event; Pause's 6 go in two)
      for (let k = 0; k < bytes.length; k += 4) {
        const part = bytes.slice(k, k + 4);
        this.running?.key(
          part.reduce((v, b, i) => v | (b << (8 * i)), 0),
          part.length,
        );
      }
    },
    pointer: (x, y, buttons) => this.running?.pointer(Math.round(x), Math.round(y), buttons),
    move: () => {},
    wheel: (delta) => this.running?.wheel(Math.sign(delta)),
    releaseAll: () => {
      for (const code of Array.from(this.down)) this.input.key(code, false);
    },
  };

  dispose(): void {
    this.view.detach();
    this.gpu?.terminate();
    this.running?.stop();
    this.running = undefined;
  }
}
