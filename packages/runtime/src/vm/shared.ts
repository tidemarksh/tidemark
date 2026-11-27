// What the threads of one running machine share, and the messages between them and the page.

import type { ScreenDevice } from "../config.ts";
import type { RelayLink } from "../machine.ts";

/** Indices into the control words (an Int32Array on a SharedArrayBuffer). */
export const CTL = {
  /** set to 1 by the page: the machine stops */
  STOP: 0,
  /** console input ring: next byte to read, next byte to write (indices into the input buffer) */
  INPUT_HEAD: 2,
  INPUT_TAIL: 3,
  /** a word the device thread sleeps on between its looks at the devices */
  TICK: 4,
  /** set to 1 by the page: the ACPI power button is pressed (the device thread takes it) */
  POWER_BUTTON: 5,
  /** the screen size the page would like (the guest is told it prefers it; 0: no wish) */
  SCREEN_W: 6,
  SCREEN_H: 7,
  /** set by the page: 1 the machine stands paused, 0 it runs (the device thread passes it on each look) */
  PAUSED: 8,
  /** set by the page: 1 the paused machine's state is wanted (Suspend); back to 0, the save is given up */
  SAVE: 9,
  /** the page's text terminal: columns and rows (the guest's virtio console takes them; 0: not known) */
  COLS: 10,
  ROWS: 11,
  /** when the guest's console last wrote something (seconds of the page's clock, as `Date.now() / 1000`) */
  CONSOLE_AT: 12,
  /** how many modules the threads that compile ahead have sent the processors' threads */
  MODS: 13,
  /** per thread that compiles ahead (`COMPILERS` words): how many of its modules the processors' threads took */
  ACKS: 14,
  WORDS: 14 + 4,
} as const;

/** Input from the page for the device thread (keys, the pointer): a ring of events of 4 words each, after a read
 *  index and a write index. Kinds: 1 a key (scan code bytes, packed, and their count), 2 the pointer (x, y in screen
 *  pixels, buttons), 3 the wheel (steps), 4 motion (dx, dy, buttons). */
export const EVENTS = { READ: 0, WRITE: 1, FIRST: 4, SIZE: 4, COUNT: 4096 } as const;
export const EVENT_KEY = 1;
export const EVENT_POINTER = 2;
export const EVENT_WHEEL = 3;
/** motion of the captured pointer (dx, dy, buttons), for the PS/2 mouse */
export const EVENT_MOUSE = 4;
export const EVENTS_BYTES = (EVENTS.FIRST + EVENTS.SIZE * EVENTS.COUNT) * 4;

export const INPUT_BYTES = 4096;

/** The size of one piece of the store of built modules. */
export const STORE_PIECE = 2 ** 30;

/** A machine of at most this much guest memory (RAM and what the machine keeps there) has a 32-bit guest memory and
 *  the VM's 32-bit module; a larger one the 64-bit ones. */
export const GUEST32_MIB = 4096;

/** The ring of requests to the threads that compile translated code ahead of the processors (an Int32Array on a
 *  SharedArrayBuffer, `Common.compile`): the number of requests written, the number taken, a word the compiling
 *  threads sleep on; then the entries, 8 words each: a stamp (the request's number + 1, once it is written), the piece
 *  of the store and the offset in it, the module's length, how many functions it has, the offset in the VM's memory
 *  of the word to set when they are compiled, the offset of the block to give the module
 *  (`tm_engine::host::CodeHost::precompile`). */
export const COMPILE = { WRITTEN: 0, TAKEN: 1, WAKE: 2, FIRST: 8, ENTRIES: 1024, WORDS: 8 + 1024 * 8 } as const;

/** How many threads compile translated code ahead of the processors. */
export const COMPILERS = 4;

/** The ring of places in the store that became free (`Common.freed`, an Int32Array: the count written, then the
 *  places / 256): a processor's thread lets go of the modules it was sent for them. */
export const FREED_RING = 1 << 16;

/** A module a thread that compiles ahead made, sent to a processor's thread before its code is made: the compiling
 *  thread (`from`), the module's place and length in the store, and the fingerprint of its bytes. */
export interface ModMessage {
  from: number;
  at: number;
  len: number;
  a: number;
  b: number;
  mod: WebAssembly.Module;
}

/** Two 32-bit hashes of `len` bytes at `off` (a multiple of 4) of `buf`: whether a module was made of the bytes that
 *  are there now. */
export function fingerprint(buf: ArrayBufferLike, off: number, len: number): [number, number] {
  const w = new Uint32Array(buf, off, len >>> 2);
  let a = 0x811c9dc5 | 0;
  let b = 0x9e3779b9 | 0;
  for (let i = 0; i < w.length; i++) {
    const x = w[i];
    a = Math.imul(a ^ x, 0x01000193);
    b = (Math.imul(b, 31) + x + (b >>> 27)) | 0;
  }
  const tail = new Uint8Array(buf, off + (len & ~3), len & 3);
  for (let i = 0; i < tail.length; i++) {
    a = Math.imul(a ^ tail[i], 0x01000193);
    b = (Math.imul(b, 31) + tail[i]) | 0;
  }
  return [a, b];
}

/** A disk: its image's file in the browser's storage (a path under the storage's root), and its size. */
export interface DiskStart {
  path: string[];
  bytes: number;
}

/** A network card: its MAC address and the network it is plugged into. */
export interface NicStart {
  mac: string;
  network: string;
}

/** A network the machine's cards are plugged into: its subnet (the network address as a number, the prefix), and
 *  whether Tidemark serves it (DHCP, DNS, the gateway). */
export interface NetworkStart {
  id: string;
  base: number;
  prefix: number;
  services: boolean;
  /** out to the internet through the relay */
  internet: boolean;
  /** the leases kept from when a tab last served it */
  leases: Uint8Array;
}

/** What every thread of the machine needs. */
export interface Common {
  /** the prefix of the module's exports that translated code imports as its runtime functions (the machine kind's) */
  runtime: string;
  /** the store of built modules: outside the VM's memory, shared by all threads */
  store: SharedArrayBuffer[];
  /** the disks, in the order the guest sees them */
  disks: DiskStart[];
  /** the CD/DVD drives (on the SATA controller's ports 0, 1, ...): their ISO images, or none (an empty drive) */
  cds: (DiskStart | null)[];
  /** the files of the cloud-init seed disk (none: no seed) */
  seed: { name: string; data: string }[];
  /** the firmware's variable store: a file of the machine, kept by the files thread */
  vars: { path: string[] } | null;
  /** the network cards, in the order the guest sees them, and their networks */
  nics: NicStart[];
  networks: NetworkStart[];
  /** the relay this browser uses (for networks that go out to the internet), if one is set */
  relay: { url: string; user: string; password: string } | null;
  ctl: SharedArrayBuffer;
  input: SharedArrayBuffer;
  events: SharedArrayBuffer;
  /** the ring of modules for the threads that compile ahead (`COMPILE`) */
  compile: SharedArrayBuffer;
  /** the ring of places in the store that became free (`FREED_RING`) */
  freed: SharedArrayBuffer;
  /** where a suspended machine's saved state is kept: its guest memory and the machine's state */
  suspend: { memory: string[]; state: string[] };
  /** the guest's Vulkan is offered (a 3D screen, when the browser has WebGPU and the machine tab asked for it): the
   *  Vulkan renderer runs in the GPU worker on the VM's memory, in a room of its own */
  vulkan: boolean;
  /** the machine's state in the log when the guest's console has been silent this many seconds (and every ten minutes
   *  while it stays silent); 0: never. The machine tab's `describe` parameter, for diagnosis */
  describe: number;
}

/** To the first thread: it builds the machine and runs processor 0. */
export interface FirstStart extends Common {
  role: "first";
  /** the machine's id (its SMBIOS UUID comes from it) */
  id: string;
  cpus: number;
  /** processor 0's thread: a port from each thread that compiles ahead (`ThreadStart.mods`) */
  mods: MessagePort[];
  wasm: Uint8Array;
  /** the firmware's code and its variable store as it is now (both empty: a kernel is started directly) */
  firmware: Uint8Array;
  firmwareVars: Uint8Array;
  kernel: Uint8Array;
  initrd: Uint8Array;
  cmdline: string;
  ramMib: number;
  /** the machine's display device (none: no screen, the serial console only) */
  screen: ScreenDevice | null;
  /** what the firmware boots from, in order */
  bootOrder: ("disk" | "cdrom" | "network")[];
  /** the user's fw_cfg files and SMBIOS OEM strings, passed as written */
  fwCfg: { name: string; text: string }[];
  smbiosStrings: string[];
  /** the machine resumes from its saved state (`suspend`) instead of starting afresh */
  restore: boolean;
}

/** A stack and a thread-local block in the VM's memory, for one more thread. */
export interface ThreadRoom {
  stackTop: number;
  tls: number;
}

/** To every other thread: a processor, the one that looks at the devices every millisecond, the one that serves
 *  the disks, or the one that carries the network cards' frames (it never blocks, so it can hear the networks). */
export interface ThreadStart extends Common, ThreadRoom {
  /** "translate": the thread the engine translates on (`tm_translate`) */
  role: "cpu" | "devices" | "disk" | "net" | "translate";
  /** the processor's number (role "cpu") */
  cpu: number;
  /** a processor's thread: a port from each thread that compiles ahead, which sends it the modules it makes */
  mods: MessagePort[];
  module: WebAssembly.Module;
  /** the VM's memory (32-bit) */
  memory: WebAssembly.Memory;
  /** the guest's memory (64-bit: the store of guest RAM) */
  guest: WebAssembly.Memory;
}

export type VmMessage =
  | { type: "console"; bytes: Uint8Array }
  | { type: "log"; text: string }
  /** from the first thread, once the machine is built: start the other threads, one room each (the other
   *  processors', then the device thread's, then the files thread's if there is a disk, firmware or a cloud-init
   *  seed, then the network thread's if there are network cards) */
  | {
      type: "threads";
      module: WebAssembly.Module;
      memory: WebAssembly.Memory;
      guest: WebAssembly.Memory;
      rooms: ThreadRoom[];
    }
  | { type: "ended"; code: number }
  /** from the first thread: where the screen's words are in the module's memory (`tm_display`) */
  /** the screen's words; a VirGL GPU's link words for the renderer worker (0: none) */
  | { type: "display"; at: number; gpu: number; vulkan: number }
  /** from the disk thread: the disk image is flushed and closed */
  | { type: "disk-closed" }
  /** from the network thread, serving a network: its leases changed (to keep) */
  | { type: "leases"; network: string; leases: Uint8Array }
  /** from the network thread: its connection to the relay changed */
  | { type: "relay"; link: RelayLink }
  /** from the device thread: the machine's state was taken (Suspend); it is being written */
  | { type: "saving" }
  /** from the device thread: the saved state is written (`bytes` of guest memory), or why it could not be */
  | { type: "saved"; bytes: number }
  | { type: "save-failed"; why: string }
  /** from the first thread: the machine was resumed from its saved state */
  | { type: "restored" };

/** How a run ended, by the code `tm_end` returns. */
export const END = [
  "stopped",
  "powered off by the guest",
  "reset by the guest",
  "shut down by the processor (triple fault)",
  "halted for good (interrupts off)",
  "stopped at something the engine does not implement",
  "stopped: its disk image could not be used",
] as const;

/** To a thread that compiles translated code ahead of the processors: it does not run the VM's module. */
export interface CompilerStart {
  role: "compiler";
  /** which of the threads that compile ahead it is */
  n: number;
  memory: WebAssembly.Memory;
  guest: WebAssembly.Memory;
  store: SharedArrayBuffer[];
  compile: SharedArrayBuffer;
  ctl: SharedArrayBuffer;
  /** a port to each processor's thread, to send it the modules made here */
  mods: MessagePort[];
}

/** What the page gives a 3D GPU's worker (gpu-worker.ts). */
export interface GpuStart {
  /** the VM's memory: the renderers run in rooms of it */
  memory: WebAssembly.Memory;
  /** the guest's memory: the bytes the renderers share with the guest are there */
  guest: WebAssembly.Memory;
  /** where the device's link words are (`tm_gpu_link`) */
  link: number;
  /** the renderer's module (its wasm is beside it) */
  renderer: string;
  /** virglrenderer's debug flags (`VREND_DEBUG`), and its whole log; the machine tab's `virgl-debug` parameter */
  debug: string | null;
  /** the recorded GL state compared with WebGL's at each context switch (a difference goes to the log); the machine
   *  tab's `virgl-check` parameter */
  check: boolean;
  /** the worker's timings in the log every two seconds; the machine tab's `virgl-stats` parameter */
  stats: boolean;
  /** the guest Vulkan renderer: its module, and where the device's link with it is in the VM's memory */
  venus: { renderer: string; link: number } | null;
  /** the Vulkan renderer's state in the log every two seconds; the machine tab's `venus-debug` parameter */
  venusDebug: boolean;
}

/** What the renderer worker tells the page. */
export type GpuMessage =
  | { type: "log"; text: string }
  /** the renderer runs: the capability sets are filled */
  | { type: "ready" }
  /** the scanout's picture, flushed by the guest */
  | { type: "frame"; picture: ImageBitmap };
