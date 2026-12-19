// What the page's threads share about the kernel for wasm (third_party/linux): the messages between them, the clock,
// and the places in the guest's memory the kernel shows them (arch/wasm/include/asm/irq.h).
import type { FileAt } from "@tidemarksh/machine";
import type { NetworkStart, NicStart, RelayLink } from "@tidemarksh/net";
import type { EngineShared, ThreadRoom } from "@tidemarksh/engine";

/** A thread of the page: a Web Worker, or Node.js's worker_threads made to look like one (tests/user/boot.mjs). */
export interface Thread {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  onmessage: ((event: MessageEvent) => void) | null;
  terminate(): void;
}

/** Starts a thread running the module at `url` (cpu.ts, watcher.ts, helper.ts, disk.ts). */
/** The machine's threads' scripts (each `<name>.ts` here). */
export type Script = "cpu" | "watcher" | "helper" | "disk" | "net" | "screen";

/** Start a thread on a script, where the page's threads are not a browser's Web Workers (Node.js's worker_threads). */
export type Spawn = (script: Script) => Thread;

/** The guest's memory: a 32-bit memory for a machine of at most 4 GiB, a 64-bit one beyond. */
export const MAX_32 = 2 ** 32;

/** Room for the modules the engine builds (3 GiB), in pieces: as the PC machine has it. */
export const STORE_PIECES = 3;

/**
 * The clock every thread reads: nanoseconds since `origin` (the first thread's performance.timeOrigin), less the time
 * the machine stood paused. A thread's own performance.now() starts at its own origin; the difference keeps the
 * numbers small, and so precise. `stood` (a SharedArrayBuffer of two BigInt64 words, `PAUSE_*`): when the clock
 * stopped (the page's nanoseconds since `origin`; 0: it runs), and how long it has stood in all.
 */
export function clock(origin: number, stood: SharedArrayBuffer): () => bigint {
  const offset = performance.timeOrigin - origin;
  const words = new BigInt64Array(stood);
  return () => {
    const since = Atomics.load(words, PAUSE_SINCE);
    const real = BigInt(Math.round((offset + performance.now()) * 1e6));
    return (since !== 0n ? since : real) - Atomics.load(words, PAUSE_TOTAL);
  };
}

/** The words of the clock's pauses (`clock`'s `stood`). */
export const PAUSE_SINCE = 0;
export const PAUSE_TOTAL = 1;
export const PAUSE_BYTES = 16;

/** A CPU's area (struct wasm_cpu_area): its pending interrupts (a bit each), then its timer's deadline. */
export const AREA_BYTES = 64;
export const AREA_PENDING = 0;
/** the page's Pause: 1 asked, 2 the CPU holds, 0 it goes on (arch/wasm/include/asm/irq.h) */
export const AREA_PAUSED = 4;
/** hold where it is until the page lets it go (Pause) */
export const IRQ_PAUSE = 1 << 9;
export const AREA_DEADLINE = 8;
/** the page's to CPU 0: the power button, Ctrl+Alt+Del (arch/wasm/include/asm/irq.h) */
export const IRQ_POWER = 1 << 6;
export const IRQ_CTRL_ALT_DEL = 1 << 7;
/** save the machine (Suspend: arch/wasm/kernel/park.c) */
export const IRQ_SUSPEND = 1 << 8;
export const IRQ_TIMER = 1;
/** "no deadline" (U64_MAX) */
export const NO_DEADLINE = 2n ** 64n - 1n;

/** The console's input: a ring of bytes on a SharedArrayBuffer, its head and tail first (Int32 words), then the
 *  bytes. The page writes at the tail; the kernel reads at the head. */
export const INPUT_BYTES = 1 << 16;
export const INPUT_HEAD = 0;
export const INPUT_TAIL = 1;
export const INPUT_AT = 8;

/** A module of the page's on a memory of its own, which every thread that uses it instantiates. */
export interface ModuleParts {
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
}

/** The engine's module and what its threads share. */
export interface EngineParts {
  module: WebAssembly.Module;
  shared: EngineShared;
}

/** A disk: its image (a file's path in Node.js; in a browser, a path in the origin's private file system) and its
 *  size in bytes as the guest sees it (a raw image's length, a qcow2 image's virtual size). */
export interface DiskImage {
  /** its file */
  file: FileAt;
  bytes: number;
  /** a copy of the file at `url`, filled as it is read (an image below: remoteHandle), its pieces marked in `fetched` */
  remote?: { url: string; size: number; fetched: FileAt };
}

/** The first CPU's thread is told how to start the kernel. */
export interface CpuStart {
  kind: "start";
  cpu: number;
  cpus: number;
  memory: WebAssembly.Memory;
  kernel: WebAssembly.Module;
  engine: EngineParts;
  devices: ModuleParts;
  /** this processor's ports from the threads that compile ahead */
  mods: MessagePort[];
  origin: number;
  /** the clock's pauses (`clock`) */
  stood: SharedArrayBuffer;
  /** the guest's RAM from 0 (the place shared with the engine is after it), where the page put the initramfs in it
   *  and its size (0: none) */
  ram: number;
  initrdAt: number;
  initrdSize: number;
  commandLine: string;
  /** the disks' sizes, and the cloud-init seed's files packed as the devices take them (none: empty) */
  disks: number[];
  /** the images the disks are over, by their names: the storages from `at` on */
  below: { at: number; names: string[] };
  /** the CD/DVD drives: the size of the image each holds (0: empty) */
  cds: number[];
  seed: Uint8Array;
  /** the network cards' MAC addresses ("52:54:00:12:34:56"), in their order */
  nics: string[];
  /** the screen (a virtio GPU, with 3D if `threeD`, and the guest's Vulkan with a pool of `pool` bytes after the RAM
   *  if it is not 0; the tablet and the keyboard), or none; `renderers`: the page runs the 3D's renderers (a
   *  browser), which the kernel waits for */
  screen: { threeD: boolean; pool: number; renderers: boolean } | null;
  input: SharedArrayBuffer;
  /** where the machine's state goes when it is saved (Suspend: its memory, and the rest), and the state it starts
   *  from instead of booting (the memory's file and the state's bytes) */
  save: { memory: FileAt; state: FileAt } | null;
  restore: { memory: FileAt; memoryBytes?: Uint8Array; state: Uint8Array } | null;
}

/** Another CPU's thread is told to enter the kernel on the CPU's idle task (arch/wasm/kernel/smp.c). */
export interface CpuSecondary {
  kind: "secondary";
  cpu: number;
  idle: bigint;
  /** a restored machine's CPU: it goes on in its idle loop */
  resume: boolean;
  memory: WebAssembly.Memory;
  kernel: WebAssembly.Module;
  engine: EngineParts;
  engineMemory: WebAssembly.Memory;
  engineRoom: ThreadRoom;
  devices: ModuleParts;
  devicesRoom: ThreadRoom;
  mods: MessagePort[];
  origin: number;
  /** the clock's pauses (`clock`) */
  stood: SharedArrayBuffer;
  input: SharedArrayBuffer;
}

/** A thread of the engine's own (helper.ts): it translates, or it compiles translated code ahead. */
export type HelperStart =
  | {
      kind: "translate";
      engine: EngineParts;
      engineMemory: WebAssembly.Memory;
      guest: WebAssembly.Memory;
      room: ThreadRoom;
    }
  | {
      kind: "compiler";
      n: number;
      engine: EngineParts;
      engineMemory: WebAssembly.Memory;
      guest: WebAssembly.Memory;
      mods: MessagePort[];
    };

/** The disks' thread (disk.ts): the devices' module and the engine's on it, and the images. */
export interface DiskStart {
  kind: "start";
  guest: WebAssembly.Memory;
  engine: EngineParts;
  engineMemory: WebAssembly.Memory;
  engineRoom: ThreadRoom;
  devices: ModuleParts;
  devicesRoom: ThreadRoom;
  disks: DiskImage[];
  /** the images the disks are over (opened after the drives') */
  below: DiskImage[];
  /** the images the CD/DVD drives hold, in the drives' order (an empty drive has none) */
  cds: DiskImage[];
}

/** The screen's thread (screen.ts): it gives the devices' module the user's keys and pointer (from the page's ring,
 *  `INPUT_EVENTS`) and the screen size the page would like, and has it publish what the screen shows. */
export interface ScreenStart {
  kind: "start";
  guest: WebAssembly.Memory;
  engine: EngineParts;
  engineMemory: WebAssembly.Memory;
  engineRoom: ThreadRoom;
  devices: ModuleParts;
  devicesRoom: ThreadRoom;
  events: SharedArrayBuffer;
  /** the machine has a screen */
  screen: boolean;
  /** what the page sends the guest agent (`agentPut`) */
  agent: SharedArrayBuffer;
}

/** What the screen's thread tells the page: where the screen's words are; what the guest agent wrote. */
export type ScreenMessage = { kind: "screen"; at: number } | { kind: "agent"; bytes: Uint8Array };

/** The guest's Vulkan's pool (the renderer's blobs), after the RAM in the guest's memory, as the PC machine's
 *  (tm_machine::VULKAN_POOL). */
export const VULKAN_POOL = 512 * 2 ** 20;

/** The ring of the user's keys and pointer (an Int32Array on a SharedArrayBuffer): the events read and written, the
 *  screen size the page would like (width, height), then `COUNT` events of `SIZE` words: what it is, and three words. */
export const INPUT_EVENTS = { READ: 0, WRITE: 1, WIDTH: 2, HEIGHT: 3, FIRST: 4, SIZE: 4, COUNT: 1024 } as const;
export const INPUT_EVENTS_BYTES = (INPUT_EVENTS.FIRST + INPUT_EVENTS.SIZE * INPUT_EVENTS.COUNT) * 4;
/** a key (its scan code set 1 bytes, their number), the pointer (x, y, buttons), the wheel (steps) */
export const EVENT_KEY = 1;
export const EVENT_POINTER = 2;
export const EVENT_WHEEL = 3;

/** The network's thread: the cards' frames, their networks' services and the relay, as the PC machine's
 *  (@tidemarksh/net on the devices' module). */
export interface NetStart {
  kind: "start";
  guest: WebAssembly.Memory;
  engine: EngineParts;
  engineMemory: WebAssembly.Memory;
  engineRoom: ThreadRoom;
  devices: ModuleParts;
  devicesRoom: ThreadRoom;
  nics: NicStart[];
  networks: NetworkStart[];
  relay: { url: string; user: string; password: string } | null;
  /** the page's end of the portal is the other end of this port */
  portal: MessagePort;
}

/** What the network's thread tells the page. */
export type NetMessage =
  | { kind: "log"; text: string }
  | { kind: "leases"; network: string; leases: Uint8Array }
  | { kind: "relay"; link: RelayLink };

/** The watcher's thread: where the CPUs' areas are, the word the kernel changes with a deadline, and the engine (to
 *  stop a CPU's program for its timer). */
export interface WatcherStart {
  kind: "start";
  memory: WebAssembly.Memory;
  origin: number;
  /** the clock's pauses (`clock`) */
  stood: SharedArrayBuffer;
  areas: number;
  changed: number;
  cpus: number;
  engine: EngineParts;
  engineMemory: WebAssembly.Memory;
  room: ThreadRoom;
}

/** What a CPU's thread tells the page. */
export type CpuMessage =
  | { kind: "console"; text: string }
  | { kind: "log"; text: string }
  | {
      kind: "engine";
      engineMemory: WebAssembly.Memory;
      engineRooms: ThreadRoom[];
      devicesRooms: ThreadRoom[];
    }
  | { kind: "places"; areas: number; changed: number }
  /** a VirGL GPU's links (the Vulkan renderer's 0: not offered): the page starts its renderers, which the kernel waits
   *  for */
  | { kind: "gpu"; link: number; vulkan: number }
  | { kind: "start-cpu"; cpu: number; idle: bigint; resume: boolean }
  /** a saved machine's memory and devices are taken (its files may go) */
  | { kind: "restored" }
  /** the machine was saved (the page stops it), or could not be (it goes on) */
  | { kind: "saved"; ok: boolean; why: string }
  | { kind: "stopped"; why: string };
