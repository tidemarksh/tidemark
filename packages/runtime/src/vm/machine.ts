// A machine that runs: the VM's wasm module in workers (a thread per processor, one for the devices, one for the
// machine's files), on one shared memory. It starts through UEFI (EDK2; its variable store is a file of the
// machine) or boots a Linux kernel directly (`KernelBoot`), with its disks (qcow2 images in the browser's storage)
// and, if it has cloud-init settings, their seed disk; its console is the serial port. There is no screen, keyboard or mouse yet, CD/DVD drives are not
// attached, and pausing and suspending are not implemented.

import { type VmConfig, cloudInitFiles } from "../config.ts";
import type { KindFiles } from "../machines.ts";
import { parseSubnet } from "../network.ts";
import { readRelaySettings } from "../relay.ts";
import { SUSPEND_FILES, type VmStore } from "../store.ts";
import {
  FakeMachine,
  type Machine,
  type MachineConsole,
  type MachineDisplay,
  type MachineInput,
  type MachineState,
  type RelayLink,
} from "../machine.ts";
import { scanCodes } from "./keymap.ts";
import {
  CTL,
  END,
  EVENTS,
  EVENTS_BYTES,
  EVENT_KEY,
  EVENT_MOUSE,
  EVENT_POINTER,
  EVENT_WHEEL,
  GUEST32_MIB,
  type CompilerStart,
  type FirstStart,
  INPUT_BYTES,
  type NetworkStart,
  type ThreadStart,
  type VmMessage,
  type GpuMessage,
  type GpuStart,
} from "./shared.ts";
import { COMPILERS, engineShared } from "@tidemarksh/engine";

/** Room for the modules the engine builds (3 GiB), in pieces. */
const STORE_PIECES = 3;
/** How long the disk thread is given to flush the disk once the processors stopped. */
const DISK_CLOSE_MS = 10_000;

type Listener<T> = (value: T) => void;

/** How long a suspend waits for every processor to stop and the disks to be idle before it gives up. */
const SAVE_WAIT_MS = 30_000;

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
  /** this run's ports between the threads that compile ahead and the processors' threads (by compiler, by processor) */
  private compilerPorts: MessagePort[][] = [];
  private cpuPorts: MessagePort[][] = [];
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
  private events: Int32Array | undefined;
  /** the module's memory and where the screen's words are in it */
  private memory: WebAssembly.Memory | undefined;
  /** the guest's memory (a frame buffer in VRAM is there) */
  private guest: WebAssembly.Memory | undefined;
  private displayAt: number | undefined;
  private canvas: HTMLCanvasElement | undefined;
  private frame = 0;
  private image: ImageData | undefined;
  private wantSize: [number, number] | undefined;
  /** the keys held down, to let go of when the page loses the keyboard */
  private readonly down = new Set<string>();
  /** a suspend waits to hear how saving went */
  private saving: ((outcome: { taken: true } | { ok: true } | { ok: false; why: string }) => void) | undefined;
  /** the machine stops because its state was saved: it ends suspended */
  private suspended = false;
  /** the page's terminal size (columns, rows), for the guest's virtio console */
  private terminalSize: [number, number] | undefined;
  /** a VirGL GPU's link words (0: none), its renderer's last picture, and the one drawn */
  private gpuLink = 0;
  /** where the Vulkan renderer's link is in the VM's memory (0: the guest's Vulkan is not offered) */
  private vulkanLink = 0;
  private picture: ImageBitmap | undefined;
  private pictureShown: ImageBitmap | undefined;
  /** the cursor last shown (see `showCursor`) */
  private cursorKey = "";
  private link: RelayLink | null = null;
  private readonly links = new Emitter<RelayLink | null>();
  private endWaiting: number | undefined;

  /** `files`: where the VM's module and the firmware are served (`cargo xtask wasm`, `cargo xtask firmware`). */
  constructor(
    private config: VmConfig,
    private readonly files: MachineFiles,
    private readonly store: VmStore,
  ) {
    // (a machine set to the text terminal has no screen device: the serial console is its only terminal)
    (this.display as { present: boolean }).present = config.display === "screen";
    // (the module's screen words say whether the guest's tablet driver runs)
    Object.defineProperty(this.display, "absolutePointer", {
      get: () => {
        if (this.memory === undefined || this.displayAt === undefined || this.workers.length === 0) return true;
        return new Uint32Array(this.memory.buffer, this.displayAt, 8)[7] !== 0;
      },
    });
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

  private setLink(link: RelayLink | null): void {
    this.link = link;
    this.links.emit(link);
  }

  private setState(state: MachineState): void {
    this.currentState = state;
    this.logs.emit(`state: ${state}`);
    this.states.emit(state);
  }

  private log(line: string): void {
    this.logs.emit(line);
  }

  async start(config?: VmConfig): Promise<void> {
    if (this.currentState !== "stopped" && this.currentState !== "error" && this.currentState !== "suspended") return;
    if (config !== undefined) {
      this.config = config;
      (this.display as { present: boolean }).present = config.display === "screen";
    }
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
      // (each machine kind has its own module and firmware, and runs on its instruction set's engine)
      const files = this.kindFiles();
      const guest32 = this.config.memoryMib <= GUEST32_MIB;
      const [wasm, engineWasm, kernel, initrd, firmware, firmwareVars] = await Promise.all([
        fetchBytes(guest32 ? files.wasm : files.wasm64, "machine's module (build it with `cargo xtask wasm`)"),
        fetchBytes(guest32 ? files.engine : files.engine64, "engine's module (build it with `cargo xtask wasm`)"),
        boot === null ? none : bootFile(boot.kernel, "kernel"),
        boot?.initrd ? bootFile(boot.initrd, "initial RAM disk") : none,
        boot === null ? fetchBytes(files.firmwareCode, "UEFI firmware (build it with `cargo xtask firmware`)") : none,
        boot === null ? this.variableStore() : none,
      ]);
      const disks = this.config.disks.map((id) => {
        const disk = images.find((image) => image.id === id);
        if (disk === undefined) throw new Error(`the disk (${id}) is no longer in the storage`);
        return { path: this.store.imageDataPath(disk.id), bytes: disk.sizeBytes };
      });
      // a suspended machine resumes from its saved state
      const restore = Boolean((await this.store.getVm(this.config.id))?.record.suspendedAt);
      if (restore) this.log("Resuming from the saved state.");
      this.run({
        role: "first",
        id: this.config.id,
        cpus: this.config.cpu.count,
        cpuModel: this.config.cpu.model,
        wasm,
        engineWasm,
        firmware,
        firmwareVars,
        kernel,
        initrd,
        cmdline: boot?.cmdline ?? "",
        ramMib: this.config.memoryMib,
        fwCfg: this.config.fwCfg,
        smbiosStrings: this.config.smbiosStrings,
        engine: engineShared(STORE_PIECES),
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
        relay: readRelaySettings(),
        vars: boot === null ? { path: this.store.vmFilePath(this.config.id, UEFI_VARS) } : null,
        screen: this.config.display === "screen" ? this.config.screenDevice : null,
        ctl: new SharedArrayBuffer(CTL.WORDS * 4),
        input: new SharedArrayBuffer(INPUT_BYTES),
        events: new SharedArrayBuffer(EVENTS_BYTES),
        // (the ports from the threads that compile ahead: made for each run)
        mods: [],
        suspend: {
          memory: this.store.vmFilePath(this.config.id, SUSPEND_FILES.memory),
          state: this.store.vmFilePath(this.config.id, SUSPEND_FILES.state),
        },
        restore,
        vulkan: await this.vulkanOffered(),
        describe: Number(new URLSearchParams(location.search).get("describe") ?? 0) || 0,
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
        return {
          id,
          base: subnet.base,
          prefix: subnet.prefix,
          services: config.services,
          internet: config.internet,
          leases,
        };
      }),
    );
  }

  /** The module and the firmware of the machine's kind (the first kind's for a machine saved before kinds were). */
  private kindFiles(): KindFiles {
    return this.files.kinds[this.config.machine] ?? Object.values(this.files.kinds)[0];
  }

  /** The machine's UEFI variable store, made from the firmware's empty one the first time. */
  private async variableStore(): Promise<Uint8Array> {
    const empty = await fetchBytes(this.kindFiles().firmwareVars, "UEFI firmware's variable store");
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
    this.events = new Int32Array(first.events);
    this.memory = undefined;
    this.guest = undefined;
    this.displayAt = undefined;
    if (this.wantSize !== undefined) {
      Atomics.store(this.ctl, CTL.SCREEN_W, this.wantSize[0]);
      Atomics.store(this.ctl, CTL.SCREEN_H, this.wantSize[1]);
    }
    if (this.terminalSize !== undefined) {
      Atomics.store(this.ctl, CTL.COLS, this.terminalSize[0]);
      Atomics.store(this.ctl, CTL.ROWS, this.terminalSize[1]);
    }
    this.pending = [];
    this.feeder = setInterval(() => this.feed(), 5);
    this.diskOpen = false;
    this.endWaiting = undefined;
    const common = {
      engine: first.engine,
      disks: first.disks,
      cds: first.cds,
      seed: first.seed,
      nics: first.nics,
      networks: first.networks,
      relay: first.relay,
      vars: first.vars,
      ctl: first.ctl,
      input: first.input,
      events: first.events,
      suspend: first.suspend,
      vulkan: first.vulkan,
      describe: first.describe,
    };
    this.receive = (message) => {
      if (message.type === "console") {
        this.output.emit(message.bytes);
      } else if (message.type === "log") {
        this.log(message.text);
      } else if (message.type === "display") {
        this.displayAt = message.at;
        this.gpuLink = message.gpu;
        this.vulkanLink = message.vulkan;
      } else if (message.type === "threads") {
        // The machine is built: the other processors, the thread that looks at the devices, the files thread, the
        // network thread.
        this.memory = message.memory;
        this.guest = message.guest;
        if (this.gpuLink !== 0) this.startGpu(message.memory, message.guest, this.gpuLink, this.vulkanLink);
        const files =
          first.disks.length > 0 || first.cds.some((cd) => cd !== null) || first.vars !== null || first.seed.length > 0;
        const roles: ThreadStart["role"][] = [
          ...Array<"cpu">(first.cpus - 1).fill("cpu"),
          "devices",
          ...(files ? ["disk" as const] : []),
          ...(first.nics.length > 0 ? ["net" as const] : []),
          "translate",
        ];
        message.rooms.forEach((room, n) => {
          const role = roles[n];
          if (role === "disk") this.diskOpen = true;
          const mods = role === "cpu" ? this.cpuPorts[n + 1] : [];
          this.spawn().postMessage(
            {
              role,
              cpu: n + 1,
              mods,
              module: message.module,
              memory: message.memory,
              guest: message.guest,
              engineModule: message.engineModule,
              engineMemory: message.engineMemory,
              engineRoom: message.engineRooms[n],
              ...room,
              ...common,
            } satisfies ThreadStart,
            mods,
          );
        });
        // the threads that compile translated code ahead
        for (let n = 0; n < COMPILERS; n++) {
          const mods = this.compilerPorts[n];
          this.spawn().postMessage(
            {
              role: "compiler",
              n,
              memory: message.engineMemory,
              guest: message.guest,
              shared: first.engine,
              mods,
            } satisfies CompilerStart,
            mods,
          );
        }
        this.setState("running");
      } else if (message.type === "saving") {
        this.log("Saving the machine's state...");
        this.saving?.({ taken: true });
      } else if (message.type === "saved") {
        this.log(`Saved the machine's state and ${Math.round(message.bytes / 2 ** 20)} MiB of its memory.`);
        this.saving?.({ ok: true });
      } else if (message.type === "save-failed") {
        this.saving?.({ ok: false, why: message.why });
      } else if (message.type === "restored") {
        // (the saved state is used: a later start begins afresh unless it is suspended again)
        void this.store.discardSuspended(this.config.id);
      } else if (message.type === "relay") {
        this.setLink(message.link);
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
    // A port from each thread that compiles ahead to each processor's thread: the modules made there are sent to
    // every processor's thread before their code is made (the browser counts the code of a module against each
    // thread that gets the module, at the moment it gets it: modules made on each thread from the bytes, as before,
    // made the collector run without end once that count passed about 8 GB in a thread)
    const toCpus: MessagePort[][] = Array.from({ length: COMPILERS }, () => []);
    const fromCompilers: MessagePort[][] = Array.from({ length: first.cpus }, () => []);
    for (let n = 0; n < COMPILERS; n++) {
      for (let k = 0; k < first.cpus; k++) {
        const channel = new MessageChannel();
        toCpus[n].push(channel.port1);
        fromCompilers[k].push(channel.port2);
      }
    }
    this.compilerPorts = toCpus;
    this.cpuPorts = fromCompilers;
    const start = { ...first, mods: fromCompilers[0] };
    this.spawn().postMessage(start, start.mods);
  }

  private end(code: number): void {
    if (this.workers.length === 0) return;
    this.endWaiting = undefined;
    this.stopThreads();
    if (this.link !== null) this.setLink(null);
    if (this.suspended) {
      this.suspended = false;
      if (code === -1 || code >= 3) {
        // (the disks may not hold what the saved state expects)
        this.log("The machine failed while it stopped: its saved state is dropped.");
        void this.store.discardSuspended(this.config.id);
        this.setState("error");
      } else {
        void this.store.markSuspended(this.config.id).then(() => {
          this.log("The machine is suspended: its next start resumes it.");
          this.setState("suspended");
        });
      }
      return;
    }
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

  /** Pause the running machine: its processors wait and its clock stands still (the guest sees no time pass). */
  pause(): void {
    if (this.currentState !== "running" || this.ctl === undefined) return;
    Atomics.store(this.ctl, CTL.PAUSED, 1);
    Atomics.notify(this.ctl, CTL.TICK);
    this.setState("paused");
  }

  resume(): void {
    if (this.currentState !== "paused" || this.ctl === undefined) return;
    Atomics.store(this.ctl, CTL.PAUSED, 0);
    Atomics.notify(this.ctl, CTL.TICK);
    this.setState("running");
  }

  /**
   * Save the machine's whole state and stop (Suspend): its next start resumes it. The machine is paused, its state
   * taken once every processor has stopped and no disk request is held, written with its memory, and then stopped
   * (the disks flushed). If the state cannot be saved, the machine goes on running.
   */
  async suspend(): Promise<void> {
    if ((this.currentState !== "running" && this.currentState !== "paused") || this.ctl === undefined) return;
    const ctl = this.ctl;
    const wasPaused = this.currentState === "paused";
    this.setState("suspending");
    Atomics.store(ctl, CTL.PAUSED, 1);
    Atomics.store(ctl, CTL.SAVE, 1);
    Atomics.notify(ctl, CTL.TICK);
    type Outcome = { taken: true } | { ok: true } | { ok: false; why: string };
    const next = () =>
      new Promise<Outcome>((resolve) => {
        this.saving = resolve;
      });
    // the state is taken once every processor stopped (a moment), then written (as long as the memory takes)
    let outcome = await Promise.race([
      next(),
      new Promise<Outcome>((resolve) =>
        setTimeout(
          () => resolve({ ok: false, why: "the machine did not stop for its state to be taken" }),
          SAVE_WAIT_MS,
        ),
      ),
    ]);
    if ("taken" in outcome) outcome = await next();
    this.saving = undefined;
    if (!("ok" in outcome) || !outcome.ok) {
      this.log(`The machine's state could not be saved: ${"why" in outcome ? outcome.why : "unknown"}. It goes on.`);
      Atomics.store(ctl, CTL.SAVE, 0);
      if (!wasPaused) Atomics.store(ctl, CTL.PAUSED, 0);
      Atomics.notify(ctl, CTL.TICK);
      this.setState(wasPaused ? "paused" : "running");
      return;
    }
    // saved: the machine stops (the disks are flushed); `end` marks it suspended
    this.suspended = true;
    Atomics.store(ctl, CTL.STOP, 1);
    Atomics.notify(ctl, CTL.TICK);
  }

  sendCtrlAltDel(): void {
    for (const [code, down] of [
      ["ControlLeft", true],
      ["AltLeft", true],
      ["Delete", true],
      ["Delete", false],
      ["AltLeft", false],
      ["ControlLeft", false],
    ] as const) {
      this.input.key(code, down);
    }
  }

  /** An input event for the device thread (dropped when the ring is full: the guest is not reading). */
  private event(kind: number, a: number, b: number, c: number): void {
    const events = this.events;
    if (events === undefined || this.workers.length === 0) return;
    const write = Atomics.load(events, EVENTS.WRITE);
    const next = (write + 1) % EVENTS.COUNT;
    if (next === Atomics.load(events, EVENTS.READ)) return;
    const at = EVENTS.FIRST + write * EVENTS.SIZE;
    events.set([kind, a, b, c], at);
    Atomics.store(events, EVENTS.WRITE, next);
    if (this.ctl !== undefined) Atomics.notify(this.ctl, CTL.TICK);
  }

  /** Draw what the guest shows, once a frame: the screen's words (from the module) say the mode and where the first
   *  pixel is; the pixels (32 bits, blue first) are copied to the canvas as they are now. */
  private draw(): void {
    const canvas = this.canvas;
    if (canvas === undefined) return;
    this.frame = requestAnimationFrame(() => this.draw());
    const memory = this.memory;
    const at = this.displayAt;
    if (memory === undefined || at === undefined || this.workers.length === 0) return;
    const words = new Uint32Array(memory.buffer, at, 17);
    const [, on, width, height, stride, low, bpp] = words;
    // (where the first pixel is: its high half is word 15; word 16 says it is in the guest's memory, a frame buffer in
    // VRAM, and not in the VM's)
    const first = low + words[15] * 2 ** 32;
    const pixels = words[16] !== 0 ? this.guest : memory;
    if (pixels === undefined) return;
    this.showCursor(memory, words);
    // a VirGL GPU's screen: the renderer worker's last picture
    if (words[14] !== 0 && on !== 0) {
      const picture = this.picture;
      const context = canvas.getContext("2d");
      if (picture === undefined || context === null) return;
      if (canvas.width !== picture.width || canvas.height !== picture.height) {
        canvas.width = picture.width;
        canvas.height = picture.height;
      }
      if (this.pictureShown !== picture) {
        context.drawImage(picture, 0, 0);
        this.pictureShown = picture;
      }
      return;
    }
    this.pictureShown = undefined;
    const context = canvas.getContext("2d");
    if (context === null) return;
    if (on === 0 || width === 0 || height === 0) {
      context.fillStyle = "#000";
      context.fillRect(0, 0, canvas.width, canvas.height);
      return;
    }
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    if (this.image === undefined || this.image.width !== width || this.image.height !== height) {
      this.image = new ImageData(width, height);
    }
    const out = this.image.data;
    const bytes = Math.ceil(bpp / 8);
    const src = new Uint8Array(pixels.buffer, first, stride * (height - 1) + width * bytes);
    for (let y = 0; y < height; y++) {
      let s = y * stride;
      let d = y * width * 4;
      if (bytes >= 3) {
        // blue, green, red (and a byte unused)
        for (let x = 0; x < width; x++, s += bytes, d += 4) {
          out[d] = src[s + 2];
          out[d + 1] = src[s + 1];
          out[d + 2] = src[s];
          out[d + 3] = 255;
        }
      } else {
        // 5-6-5 (16) or 5-5-5 (15) bits, little-endian
        const green = bpp === 16 ? 6 : 5;
        for (let x = 0; x < width; x++, s += 2, d += 4) {
          const v = src[s] | (src[s + 1] << 8);
          out[d] = (((v >> (5 + green)) & 31) * 255) / 31;
          out[d + 1] = (((v >> 5) & ((1 << green) - 1)) * 255) / ((1 << green) - 1);
          out[d + 2] = ((v & 31) * 255) / 31;
          out[d + 3] = 255;
        }
      }
    }
    context.putImageData(this.image, 0, 0);
  }

  /**
   * A virtio GPU's cursor, as the screen's CSS cursor (its image and hot spot): it follows the user's pointer with no
   * delay, as the guest's would (the tablet puts the guest's where the user's is). The guest hiding it hides it.
   * A display without a cursor of its own keeps the page's.
   */
  private showCursor(memory: WebAssembly.Memory, words: Uint32Array): void {
    const canvas = this.canvas!;
    const [shape, visible, hotX, hotY, image, own] = words.subarray(8, 14);
    const key = own === 0 ? "" : shape === 0 ? "-" : `${shape}:${visible}:${hotX}:${hotY}`;
    if (key === this.cursorKey) return;
    this.cursorKey = key;
    if (own === 0 || shape === 0) {
      canvas.style.cursor = "";
      return;
    }
    if (visible === 0) {
      canvas.style.cursor = "none";
      return;
    }
    const side = 64;
    const src = new Uint8Array(memory.buffer, image, side * side * 4);
    const pixels = new ImageData(side, side);
    for (let k = 0; k < side * side * 4; k += 4) {
      pixels.data[k] = src[k + 2];
      pixels.data[k + 1] = src[k + 1];
      pixels.data[k + 2] = src[k];
      pixels.data[k + 3] = src[k + 3];
    }
    const drawn = document.createElement("canvas");
    drawn.width = side;
    drawn.height = side;
    drawn.getContext("2d")!.putImageData(pixels, 0, 0);
    canvas.style.cursor = `url(${drawn.toDataURL()}) ${Math.min(hotX, side - 1)} ${Math.min(hotY, side - 1)}, default`;
  }

  /** Whether the guest's Vulkan is offered: a 3D screen, when the browser has WebGPU and the machine tab asked for it
   *  (its `vulkan` parameter). */
  private async vulkanOffered(): Promise<boolean> {
    if (this.config.display !== "screen" || this.config.screenDevice !== "virgl") return false;
    if (!new URLSearchParams(location.search).has("vulkan")) return false;
    const gpu = (navigator as Navigator & { gpu?: { requestAdapter(): Promise<unknown> } }).gpu;
    if ((await gpu?.requestAdapter().catch(() => null)) == null) {
      this.log("3D: the browser has no WebGPU: the guest's Vulkan is not offered");
      return false;
    }
    return true;
  }

  /** A 3D GPU's renderers: their own worker, on the machine's memories, with the device's links (the Vulkan renderer's
   *  0 if the guest's Vulkan is not offered). */
  private startGpu(memory: WebAssembly.Memory, guest: WebAssembly.Memory, link: number, vulkan: number): void {
    const worker = new Worker(new URL("./gpu-worker.ts", import.meta.url), { type: "module" });
    worker.onmessage = (event: MessageEvent<GpuMessage>) => {
      const message = event.data;
      if (message.type === "log") this.log(message.text);
      else if (message.type === "ready") this.log("3D: the renderer runs on WebGL2");
      else if (message.type === "frame") {
        this.picture?.close();
        this.picture = message.picture;
      }
    };
    worker.onerror = (event) => this.log(`3D: the renderer stopped: ${event.message}`);
    worker.postMessage({
      memory,
      guest,
      link,
      renderer: new URL(this.files.virgl, location.href).href,
      debug: new URLSearchParams(location.search).get("virgl-debug"),
      check: new URLSearchParams(location.search).has("virgl-check"),
      stats: new URLSearchParams(location.search).has("virgl-stats"),
      venus: vulkan === 0 ? null : { renderer: new URL(this.files.venus, location.href).href, link: vulkan },
      venusDebug: new URLSearchParams(location.search).has("venus-debug"),
    } satisfies GpuStart);
    this.workers.push(worker);
  }

  readonly console: MachineConsole = {
    onOutput: (listener) => this.output.on(listener),
    write: (bytes) => {
      this.pending.push(...bytes);
      this.feed();
    },
    // (the guest's virtio console takes the size, and resizes its hvc0; the serial port has none)
    resize: (columns, rows) => {
      this.terminalSize = [columns, rows];
      if (this.ctl !== undefined) {
        Atomics.store(this.ctl, CTL.COLS, columns);
        Atomics.store(this.ctl, CTL.ROWS, rows);
        Atomics.notify(this.ctl, CTL.TICK);
      }
    },
  };

  // the standard VGA's screen, if the machine has one (else the serial console is its only terminal)
  readonly display: MachineDisplay = {
    present: true,
    absolutePointer: true,
    attach: (canvas) => {
      this.canvas = canvas;
      cancelAnimationFrame(this.frame);
      this.draw();
    },
    // (the guest is told the screen prefers this size; it takes it when it next sets a mode)
    requestSize: (width, height) => {
      this.wantSize = [Math.round(width), Math.round(height)];
      if (this.ctl !== undefined) {
        Atomics.store(this.ctl, CTL.SCREEN_W, this.wantSize[0]);
        Atomics.store(this.ctl, CTL.SCREEN_H, this.wantSize[1]);
      }
    },
    screenshot: () =>
      new Promise((resolve, reject) => {
        if (this.canvas === undefined) return reject(new Error("the screen is not shown"));
        this.canvas.toBlob((blob) => (blob === null ? reject(new Error("no picture")) : resolve(blob)), "image/png");
      }),
  };

  readonly input: MachineInput = {
    key: (code, down) => {
      const bytes = scanCodes(code, down);
      if (down) this.down.add(code);
      else this.down.delete(code);
      // (up to 4 bytes an event; Pause's 6 go in two)
      for (let k = 0; k < bytes.length; k += 4) {
        const part = bytes.slice(k, k + 4);
        this.event(
          EVENT_KEY,
          part.reduce((v, b, i) => v | (b << (8 * i)), 0),
          part.length,
          0,
        );
      }
    },
    pointer: (x, y, buttons) => this.event(EVENT_POINTER, Math.round(x), Math.round(y), buttons),
    move: (dx, dy, buttons) => this.event(EVENT_MOUSE, Math.round(dx), Math.round(dy), buttons),
    wheel: (delta) => this.event(EVENT_WHEEL, Math.sign(delta), 0, 0),
    releaseAll: () => {
      for (const code of Array.from(this.down)) this.input.key(code, false);
    },
  };

  dispose(): void {
    this.restart = false;
    cancelAnimationFrame(this.frame);
    this.canvas = undefined;
    this.stopThreads();
  }
}

/** Where the files a machine runs on are served: each machine kind's (by its name and the names it had before), and
 *  the renderer's. */
export interface MachineFiles {
  kinds: Record<string, KindFiles>;
  /** the guest OpenGL renderer's module (a VirGL GPU's; its wasm beside it) */
  virgl: string;
  /** the guest Vulkan renderer's module */
  venus: string;
}

/** A machine's file that holds its UEFI variables. */
const UEFI_VARS = "uefi-vars";

/** The machine for a configuration: the real one for UEFI and for a kernel started directly, else the stand-in. */
export function createMachine(config: VmConfig, options: { files: MachineFiles; store: VmStore }): Machine {
  return config.kernelBoot === null && config.firmware !== "uefi"
    ? new FakeMachine(config)
    : new VmMachine(config, options.files, options.store);
}
