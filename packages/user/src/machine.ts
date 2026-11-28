// A machine of the program product as the web UI drives a machine (packages/runtime's `Machine`): made from the same
// settings (`VmConfig`) and the same storage (`VmStore`: the images, the networks and their leases) as the system
// product's, started with the program product's kernel for wasm (third_party/linux) instead of firmware. The disks are
// the machine's images in the origin's private file system (raw or qcow2, as the system product imports them), the
// cloud-init seed is made from the settings as the system product's, the network cards are on the same networks and
// the same relay; the console is the kernel's (hvc0) in the page's text terminal.
import {
  type Machine,
  type MachineConsole,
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
} from "@tidemarksh/runtime";
import { type Machine as Running, boot } from "./index.ts";
import type { NetworkStart } from "@tidemarksh/net";

/** Where the program product's modules are served (`cargo xtask linux x86_64`, `cargo xtask wasm user`). */
export interface UserFiles {
  kernel32: string;
  kernel64: string;
  engine32: string;
  engine64: string;
  devices32: string;
  devices64: string;
}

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

  constructor(
    private config: VmConfig,
    private readonly files: UserFiles,
    private readonly store: VmStore,
  ) {}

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
    this.setState("starting");
    try {
      const f = this.files;
      const [kernel32, kernel64, engine32, engine64, devices32, devices64] = await Promise.all(
        [f.kernel32, f.kernel64, f.engine32, f.engine64, f.devices32, f.devices64].map(module),
      );
      const images = await this.store.listImages();
      const disks = this.config.disks.map((id) => {
        const disk = images.find((image) => image.id === id);
        if (disk === undefined) throw new Error(`the disk (${id}) is no longer in the storage`);
        return { file: this.store.imageDataPath(disk.id).join("/"), bytes: disk.sizeBytes };
      });
      const networks = await this.networks();
      // a suspended machine goes on from its saved state (as the system product's: SUSPEND_FILES)
      const id = this.config.id;
      const path = (name: string) => this.store.vmFilePath(id, name).join("/");
      let restore: { memory: string; state: Uint8Array } | undefined;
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
        kernel32,
        kernel64,
        engine32,
        engine64,
        devices32,
        devices64,
        mib: this.config.memoryMib,
        cpus: this.config.cpu.count,
        commandLine: this.config.kernelBoot?.cmdline || DEFAULT_COMMAND_LINE,
        disks,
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
        spawn: (url) => new Worker(url, { type: "module" }),
        console: (text) => this.output.emit(this.encoder.encode(text)),
        log: (text) => this.logs.emit(text),
      });
      this.running = running;
      this.setState("running");
      const why = await running.stopped;
      if (this.running !== running) return;
      this.running = undefined;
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

  readonly console: MachineConsole = {
    onOutput: (listener) => this.output.on(listener),
    write: (bytes) => this.running?.write(bytes),
    // (the kernel's console, hvc0, has no size)
    resize: () => {},
  };

  /** No screen yet: the console is the text terminal. */
  readonly display: MachineDisplay = {
    present: false,
    absolutePointer: true,
    attach: () => {},
    requestSize: () => {},
    screenshot: () => Promise.reject(new Error("this machine has no screen")),
  };

  readonly input: MachineInput = {
    key: () => {},
    pointer: () => {},
    move: () => {},
    wheel: () => {},
    releaseAll: () => {},
  };

  dispose(): void {
    this.running?.stop();
    this.running = undefined;
  }
}
