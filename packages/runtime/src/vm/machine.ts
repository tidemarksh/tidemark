// A machine that runs: the VM's wasm module in workers (a thread per processor and one for the devices), on one
// shared memory. It boots a Linux kernel directly (`KernelBoot`); its console is the serial port. There is no
// screen, keyboard or mouse yet, and pausing, suspending and the ACPI power button are not implemented.

import { LIMITS, type VmConfig } from "../config.ts";
import {
  FakeMachine,
  type Machine,
  type MachineConsole,
  type MachineDisplay,
  type MachineInput,
  type MachineState,
} from "../machine.ts";
import { CTL, END, type FirstStart, INPUT_BYTES, STORE_PIECE, type ThreadStart, type VmMessage } from "./shared.ts";

/** Room for the modules the engine builds (3 GiB) and for what the guest writes to its disk (8 GiB), in pieces. */
const STORE_PIECES = 3;
const BLOCK_PIECES = 8;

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

async function sizeOf(url: string): Promise<number> {
  const response = await fetch(url, { method: "HEAD" });
  const bytes = Number(response.headers.get("content-length"));
  if (!response.ok || !(bytes > 0)) throw new Error(`cannot tell the size of the disk at ${url}`);
  return bytes;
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

  /** `wasmUrl`: where the VM's module is served (`cargo xtask wasm` builds it). */
  constructor(
    private readonly config: VmConfig,
    private readonly wasmUrl: string,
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
    if (boot === null) {
      this.log("This machine boots through the firmware, which is not implemented yet: boot a kernel directly.");
      this.setState("error");
      return;
    }
    if (this.config.memoryMib > LIMITS.maxRunnableMemoryMib) {
      this.log(
        `The machine has ${this.config.memoryMib} MiB of memory; it can have at most ${LIMITS.maxRunnableMemoryMib} MiB for now.`,
      );
      this.setState("error");
      return;
    }
    this.setState("starting");
    try {
      const diskUrl = this.config.diskUrls[0];
      const [wasm, kernel, initrd, diskBytes] = await Promise.all([
        fetchBytes(this.wasmUrl, "VM's module (build it with `cargo xtask wasm`)"),
        fetchBytes(new URL(boot.kernel, location.href).href, "kernel"),
        boot.initrd.trim() === "" ? new Uint8Array() : fetchBytes(new URL(boot.initrd, location.href).href, "initrd"),
        diskUrl === undefined ? 0 : sizeOf(new URL(diskUrl, location.href).href),
      ]);
      if (this.config.diskUrls.length > 1) this.log("Only the first disk from a URL is attached for now.");
      this.run({
        role: "first",
        cpus: this.config.cpu.count,
        wasm,
        kernel,
        initrd,
        cmdline: boot.cmdline,
        ramMib: this.config.memoryMib,
        store: Array.from({ length: STORE_PIECES }, () => new SharedArrayBuffer(STORE_PIECE)),
        blocks: Array.from({ length: BLOCK_PIECES }, () => new SharedArrayBuffer(STORE_PIECE)),
        disk: { url: diskUrl === undefined ? "" : new URL(diskUrl, location.href).href, bytes: diskBytes },
        ctl: new SharedArrayBuffer(CTL.WORDS * 4),
        input: new SharedArrayBuffer(INPUT_BYTES),
      });
    } catch (error) {
      this.log(`The machine could not start: ${error instanceof Error ? error.message : String(error)}`);
      this.setState("error");
    }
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
    const common = {
      store: first.store,
      blocks: first.blocks,
      disk: first.disk,
      ctl: first.ctl,
      input: first.input,
    };
    this.receive = (message) => {
      if (message.type === "console") {
        this.output.emit(message.bytes);
      } else if (message.type === "log") {
        this.log(message.text);
      } else if (message.type === "threads") {
        // The machine is built: the other processors, and the thread that looks at the devices (the last room).
        message.rooms.forEach((room, n) => {
          const role = n === message.rooms.length - 1 ? "devices" : "cpu";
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
      } else {
        this.end(message.code);
      }
    };
    this.spawn().postMessage(first);
  }

  private end(code: number): void {
    if (this.workers.length === 0) return;
    this.stopThreads();
    this.log(`The machine ${END[code] ?? "failed to start"}.`);
    this.setState(code === -1 || code === 3 || code === 4 || code === 5 ? "error" : "stopped");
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
    this.notImplemented("The ACPI power button");
  }

  powerOff(): void {
    if (this.workers.length === 0) return;
    this.setState("stopping");
    // The device thread passes the stop on; the first thread then reports the end.
    Atomics.store(this.ctl!, CTL.STOP, 1);
    Atomics.notify(this.ctl!, CTL.TICK);
    // (a machine that does not answer is stopped anyway)
    const run = this.runNumber;
    setTimeout(() => {
      if (run === this.runNumber) this.end(0);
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

  readonly display: MachineDisplay = {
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
export function createMachine(config: VmConfig, options: { wasmUrl: string }): Machine {
  return config.kernelBoot === null ? new FakeMachine(config) : new VmMachine(config, options.wasmUrl);
}
