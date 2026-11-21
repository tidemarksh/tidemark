// What the threads of one running machine share, and the messages between them and the page.

/** Indices into the control words (an Int32Array on a SharedArrayBuffer). */
export const CTL = {
  /** set to 1 by the page: the machine stops */
  STOP: 0,
  /** console input ring: next byte to read, next byte to write (indices into the input buffer) */
  INPUT_HEAD: 2,
  INPUT_TAIL: 3,
  /** a word the device thread sleeps on between its looks at the devices */
  TICK: 4,
  WORDS: 8,
} as const;

export const INPUT_BYTES = 4096;

/** The size of one piece of the store of built modules and of the room for written disk blocks. */
export const STORE_PIECE = 2 ** 30;

/** What every thread of the machine needs. */
export interface Common {
  /** the store of built modules: outside the VM's memory, shared by all threads */
  store: SharedArrayBuffer[];
  /** room for the blocks of the disk that the guest writes */
  blocks: SharedArrayBuffer[];
  /** the disk image, read on demand; none when `bytes` is 0 */
  disk: { url: string; bytes: number };
  ctl: SharedArrayBuffer;
  input: SharedArrayBuffer;
}

/** To the first thread: it builds the machine and runs processor 0. */
export interface FirstStart extends Common {
  role: "first";
  cpus: number;
  wasm: Uint8Array;
  kernel: Uint8Array;
  initrd: Uint8Array;
  cmdline: string;
  ramMib: number;
}

/** A stack and a thread-local block in the VM's memory, for one more thread. */
export interface ThreadRoom {
  stackTop: number;
  tls: number;
}

/** To every other thread: a processor, or the one that looks at the devices every millisecond. */
export interface ThreadStart extends Common, ThreadRoom {
  role: "cpu" | "devices";
  /** the processor's number (role "cpu") */
  cpu: number;
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
}

export type VmMessage =
  | { type: "console"; bytes: Uint8Array }
  | { type: "log"; text: string }
  /** from the first thread, once the machine is built: start the other threads (one room each; the last is for the
   *  device thread) */
  | { type: "threads"; module: WebAssembly.Module; memory: WebAssembly.Memory; rooms: ThreadRoom[] }
  | { type: "ended"; code: number };

/** How a run ended, by the code `tm_end` returns. */
export const END = [
  "stopped",
  "powered off by the guest",
  "reset by the guest",
  "shut down by the processor (triple fault)",
  "halted for good (interrupts off)",
  "stopped at something the engine does not implement",
] as const;
