// A machine that runs: the VM's wasm module in workers (a thread per processor, one for the devices, one for the
// machine's files), on one shared memory. It starts through UEFI (EDK2's OVMF; its variable store is a file of the
// machine) or boots a Linux kernel directly (`KernelBoot`), with its disks (qcow2 images in the browser's storage)
// and, if it has cloud-init settings, their seed disk; its console is the serial port. There is no screen, keyboard or mouse yet, CD/DVD drives are not
// attached, and pausing and suspending are not implemented.

import { type VmConfig, cloudInitFiles } from "../config.ts";
import { parseSubnet } from "../network.ts";
import type { VmStore } from "../store.ts";
import {
  FakeMachine,
  type Machine,
  type MachineConsole,
  type MachineDisplay,
  type MachineInput,
  type MachineState,
} from "../machine.ts";
import {
  CTL,
  END,
  type FirstStart,
  INPUT_BYTES,
  type NetworkStart,
  STORE_PIECE,
  type ThreadStart,
  type VmMessage,
} from "./shared.ts";

/** Room for the modules the engine builds (3 GiB), in pieces. */
const STORE_PIECES = 3;
/** How long the disk thread is given to flush the disk once the processors stopped. */
const DISK_CLOSE_MS = 10_000;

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

async function fetchBytes(url: string, what: string): Promise<Uint8Array> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`cannot read the ${what} at ${url}: ${response.status} ${response.statusText}`);
  return new Uint8Array(await response.arrayBuffer());
}

export class VmMachine implements Machine {
  private currentState: MachineState = "stopped";
  private readonly states = new Emitter<MachineState>();
  private readonly logs = new Emitter<string>();
  private readonly output = new Emitter<Uint8Array>();
  private workers: Worker[] = [];
  private ctl: Int32Array | undefined;
  private inputRing: Uint8Array | undefined;
  private pending: number[] = [];
  private feeder: ReturnType<typeof setInterval> | undefined;
  /** Start again once this run has ended (a reset). */
  private restart = false;
  /** Counts the runs, so that a timer of an earlier run cannot end a later one. */
  private runNumber = 0;
  private receive: (message: VmMessage) => void = () => {};
  /** The disk thread has the disk's file open; and how the run ended, once the processors stopped before it closed. */
  private diskOpen = false;
  private endWaiting: number | undefined;

  /** `files`: where the VM's module and the firmware are served (`cargo xtask wasm`, `cargo xtask firmware`). */
  constructor(
    private readonly config: VmConfig,
    private readonly files: MachineFiles,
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

  private setState(state: MachineState): void {
    this.currentState = state;
    this.logs.emit(`state: ${state}`);
    this.states.emit(state);
  }

  private log(line: string): void {
    this.logs.emit(line);
  }

  async start(): Promise<void> {
    if (this.currentState !== "stopped" && this.currentState !== "error") return;
    const boot = this.config.kernelBoot;
    if (boot === null && this.config.firmware !== "uefi") {
      this.log("BIOS is not implemented yet: start the machine through UEFI, or boot a kernel directly.");
      this.setState("error");
      return;
    }
    this.setState("starting");
    try {
      const images = await this.store.listImages();
      const bootFile = async (id: string, what: string) => {
        const blob = await this.store.readImage(id);
        if (blob === undefined) throw new Error(`the ${what} (${id}) is no longer in the storage`);
        return new Uint8Array(await blob.arrayBuffer());
      };
      const none = Promise.resolve(new Uint8Array());
      const [wasm, kernel, initrd, firmware, firmwareVars] = await Promise.all([
        fetchBytes(this.files.wasm, "VM's module (build it with `cargo xtask wasm`)"),
        boot === null ? none : bootFile(boot.kernel, "kernel"),
        boot?.initrd ? bootFile(boot.initrd, "initial RAM disk") : none,
        boot === null
          ? fetchBytes(this.files.firmwareCode, "UEFI firmware (build it with `cargo xtask firmware`)")
          : none,
        boot === null ? this.variableStore() : none,
      ]);
      const disks = this.config.disks.map((id) => {
        const disk = images.find((image) => image.id === id);
        if (disk === undefined) throw new Error(`the disk (${id}) is no longer in the storage`);
        return { path: this.store.imageDataPath(disk.id), bytes: disk.sizeBytes };
      });
      this.run({
        role: "first",
        id: this.config.id,
        cpus: this.config.cpu.count,
        wasm,
        firmware,
        firmwareVars,
        kernel,
        initrd,
        cmdline: boot?.cmdline ?? "",
        ramMib: this.config.memoryMib,
        fwCfg: this.config.fwCfg,
        smbiosStrings: this.config.smbiosStrings,
        store: Array.from({ length: STORE_PIECES }, () => new SharedArrayBuffer(STORE_PIECE)),
        disks,
        cds: this.config.cdroms.map((id) => {
          if (id === null) return null;
          const iso = images.find((image) => image.id === id);
          if (iso === undefined) throw new Error(`the ISO image (${id}) is no longer in the storage`);
          return { path: this.store.imageDataPath(iso.id), bytes: iso.sizeBytes };
        }),
        bootOrder: this.config.bootOrder,
        seed: cloudInitFiles(this.config),
        nics: this.config.nics.map((nic) => ({ mac: nic.mac, network: nic.network })),
        networks: await this.networks(),
        vars: boot === null ? { path: this.store.vmFilePath(this.config.id, UEFI_VARS) } : null,
        ctl: new SharedArrayBuffer(CTL.WORDS * 4),
        input: new SharedArrayBuffer(INPUT_BYTES),
      });
    } catch (error) {
      this.log(`The machine could not start: ${error instanceof Error ? error.message : String(error)}`);
      this.setState("error");
    }
  }

  /** The networks the machine's cards are plugged into. */
  private async networks(): Promise<NetworkStart[]> {
    const configs = (await this.store.listNetworks()).map((summary) => summary.config);
    const ids = [...new Set(this.config.nics.map((nic) => nic.network))];
    return Promise.all(
      ids.map(async (id) => {
        const config = configs.find((network) => network.id === id);
        if (config === undefined) throw new Error(`a network card is plugged into a network that no longer exists`);
        const subnet = parseSubnet(config.subnet);
        if (subnet === undefined) throw new Error(`the network "${config.name}" has no valid subnet`);
        const leases = await this.store.readNetworkLeases(id);
        return { id, base: subnet.base, prefix: subnet.prefix, services: config.services, leases };
      }),
    );
  }

  /** The machine's UEFI variable store, made from the firmware's empty one the first time. */
  private async variableStore(): Promise<Uint8Array> {
    const empty = await fetchBytes(this.files.firmwareVars, "UEFI firmware's variable store");
    const saved = await this.store.readVmFile(this.config.id, UEFI_VARS);
    if (saved === undefined) {
      await this.store.writeVmFile(this.config.id, UEFI_VARS, empty);
      return empty;
    }
    // (the firmware finds its store at a place that follows from its size: a store of another size is not used)
    if (saved.size !== empty.length) {
      throw new Error(
        `the machine's UEFI variables (${saved.size} bytes) do not fit this firmware's store (${empty.length} bytes)`,
      );
    }
    return new Uint8Array(await saved.arrayBuffer());
  }

  private spawn(): Worker {
    const worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module" });
    worker.onerror = (event) => {
      this.log(`A thread of the machine failed: ${event.message}`);
      this.end(-1);
    };
    worker.onmessage = (event: MessageEvent<VmMessage>) => this.receive(event.data);
    this.workers.push(worker);
    return worker;
  }

  private run(first: FirstStart): void {
    this.runNumber++;
    this.ctl = new Int32Array(first.ctl);
    this.inputRing = new Uint8Array(first.input);
    this.pending = [];
    this.feeder = setInterval(() => this.feed(), 5);
    this.diskOpen = false;
    this.endWaiting = undefined;
    const common = {
      store: first.store,
      disks: first.disks,
      cds: first.cds,
      seed: first.seed,
      nics: first.nics,
      networks: first.networks,
      vars: first.vars,
      ctl: first.ctl,
      input: first.input,
    };
    this.receive = (message) => {
      if (message.type === "console") {
        this.output.emit(message.bytes);
      } else if (message.type === "log") {
        this.log(message.text);
      } else if (message.type === "threads") {
        // The machine is built: the other processors, the thread that looks at the devices, the files thread, the
        // network thread.
        const files =
          first.disks.length > 0 || first.cds.some((cd) => cd !== null) || first.vars !== null || first.seed.length > 0;
        const roles: ThreadStart["role"][] = [
          ...Array<"cpu">(first.cpus - 1).fill("cpu"),
          "devices",
          ...(files ? ["disk" as const] : []),
          ...(first.nics.length > 0 ? ["net" as const] : []),
        ];
        message.rooms.forEach((room, n) => {
          const role = roles[n];
          if (role === "disk") this.diskOpen = true;
          this.spawn().postMessage({
            role,
            cpu: n + 1,
            module: message.module,
            memory: message.memory,
            ...room,
            ...common,
          } satisfies ThreadStart);
        });
        this.setState("running");
      } else if (message.type === "leases") {
        void this.store.writeNetworkLeases(message.network, message.leases);
      } else if (message.type === "disk-closed") {
        this.diskOpen = false;
        if (this.endWaiting !== undefined) this.end(this.endWaiting);
      } else if (this.diskOpen) {
        // the processors stopped: the disk is flushed before the threads go
        this.endWaiting = message.code;
        const run = this.runNumber;
        setTimeout(() => {
          if (run === this.runNumber && this.endWaiting !== undefined) {
            this.log("The disk was not flushed in time: what the guest wrote since it last flushed may be lost.");
            this.end(this.endWaiting);
          }
        }, DISK_CLOSE_MS);
      } else {
        this.end(message.code);
      }
    };
    this.spawn().postMessage(first);
  }

  private end(code: number): void {
    if (this.workers.length === 0) return;
    this.endWaiting = undefined;
    this.stopThreads();
    this.log(`The machine ${END[code] ?? "failed to start"}.`);
    this.setState(code === -1 || code >= 3 ? "error" : "stopped");
    if (this.restart || code === 2) {
      this.restart = false;
      void this.start();
    }
  }

  private stopThreads(): void {
    if (this.ctl !== undefined) {
      Atomics.store(this.ctl, CTL.STOP, 1);
      Atomics.notify(this.ctl, CTL.TICK);
    }
    clearInterval(this.feeder);
    for (const worker of this.workers) worker.terminate();
    this.workers = [];
  }

  /** Console input waits here until the ring, which the guest empties as it reads, has room for it. */
  private feed(): void {
    const ctl = this.ctl;
    const input = this.inputRing;
    if (ctl === undefined || input === undefined || this.pending.length === 0) return;
    const head = Atomics.load(ctl, CTL.INPUT_HEAD);
    let tail = Atomics.load(ctl, CTL.INPUT_TAIL);
    let n = 0;
    while (n < this.pending.length && (tail + 1) % INPUT_BYTES !== head) {
      input[tail] = this.pending[n++];
      tail = (tail + 1) % INPUT_BYTES;
    }
    if (n === 0) return;
    this.pending = this.pending.slice(n);
    Atomics.store(ctl, CTL.INPUT_TAIL, tail);
  }

  private notImplemented(what: string): void {
    this.log(`${what} is not implemented yet for this machine.`);
  }

  powerButton(): void {
    if (this.ctl === undefined || this.workers.length === 0) return;
    Atomics.store(this.ctl, CTL.POWER_BUTTON, 1);
    Atomics.notify(this.ctl, CTL.TICK);
  }

  powerOff(): void {
    if (this.workers.length === 0) return;
    this.setState("stopping");
    // The device thread passes the stop on; the first thread then reports the end.
    Atomics.store(this.ctl!, CTL.STOP, 1);
    Atomics.notify(this.ctl!, CTL.TICK);
    // (a machine whose processors do not stop is stopped anyway; one that is flushing its disk is given the time)
    const run = this.runNumber;
    setTimeout(() => {
      if (run === this.runNumber && this.endWaiting === undefined) this.end(0);
    }, 3000);
  }

  reset(): void {
    if (this.workers.length === 0) return;
    this.restart = true;
    this.powerOff();
  }

  pause(): void {
    this.notImplemented("Pausing");
  }

  resume(): void {
    this.notImplemented("Resuming");
  }

  suspend(): Promise<void> {
    this.notImplemented("Suspending");
    return Promise.resolve();
  }

  sendCtrlAltDel(): void {
    this.notImplemented("A keyboard");
  }

  readonly console: MachineConsole = {
    onOutput: (listener) => this.output.on(listener),
    write: (bytes) => {
      this.pending.push(...bytes);
      this.feed();
    },
    // (a serial port has no size: the guest learns it with stty, or not at all)
    resize: () => {},
  };

  // (no screen device yet: the serial console is the machine's terminal)
  readonly display: MachineDisplay = {
    present: false,
    attach: () => {},
    requestSize: () => {},
    screenshot: () => Promise.reject(new Error("this machine has no screen")),
  };

  readonly input: MachineInput = {
    key: () => {},
    pointer: () => {},
    wheel: () => {},
    releaseAll: () => {},
  };

  dispose(): void {
    this.restart = false;
    this.stopThreads();
  }
}

/** The machine for a configuration: the real one for a machine that boots a kernel directly, else the stand-in. */
/** Where the files a machine runs on are served. */
export interface MachineFiles {
  wasm: string;
  /** the UEFI firmware's code and its empty variable store */
  firmwareCode: string;
  firmwareVars: string;
}

/** A machine's file that holds its UEFI variables. */
const UEFI_VARS = "uefi-vars";

/** The machine for a configuration: the real one for UEFI and for a kernel started directly, else the stand-in. */
export function createMachine(config: VmConfig, options: { files: MachineFiles; store: VmStore }): Machine {
  return config.kernelBoot === null && config.firmware !== "uefi"
    ? new FakeMachine(config)
    : new VmMachine(config, options.files, options.store);
}
