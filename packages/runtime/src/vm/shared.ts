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
  /** set to 1 by the page: the ACPI power button is pressed (the device thread takes it) */
  POWER_BUTTON: 5,
  WORDS: 8,
} as const;

export const INPUT_BYTES = 4096;

/** The size of one piece of the store of built modules. */
export const STORE_PIECE = 2 ** 30;

/** A disk: its image's file in the browser's storage (a path under the storage's root), and its size. */
export interface DiskStart {
  path: string[];
  bytes: number;
}

/** What every thread of the machine needs. */
export interface Common {
  /** the store of built modules: outside the VM's memory, shared by all threads */
  store: SharedArrayBuffer[];
  /** the disks, in the order the guest sees them */
  disks: DiskStart[];
  /** the files of the cloud-init seed disk (none: no seed) */
  seed: { name: string; data: string }[];
  /** the firmware's variable store: a file of the machine, kept by the files thread */
  vars: { path: string[] } | null;
  ctl: SharedArrayBuffer;
  input: SharedArrayBuffer;
}

/** To the first thread: it builds the machine and runs processor 0. */
export interface FirstStart extends Common {
  role: "first";
  /** the machine's id (its SMBIOS UUID comes from it) */
  id: string;
  cpus: number;
  wasm: Uint8Array;
  /** the firmware's code and its variable store as it is now (both empty: a kernel is started directly) */
  firmware: Uint8Array;
  firmwareVars: Uint8Array;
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

/** To every other thread: a processor, the one that looks at the devices every millisecond, or the one that serves
 *  the disk. */
export interface ThreadStart extends Common, ThreadRoom {
  role: "cpu" | "devices" | "disk";
  /** the processor's number (role "cpu") */
  cpu: number;
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
}

export type VmMessage =
  | { type: "console"; bytes: Uint8Array }
  | { type: "log"; text: string }
  /** from the first thread, once the machine is built: start the other threads, one room each (the other
   *  processors', then the device thread's, then the files thread's if there is a disk or firmware) */
  | { type: "threads"; module: WebAssembly.Module; memory: WebAssembly.Memory; rooms: ThreadRoom[] }
  | { type: "ended"; code: number }
  /** from the disk thread: the disk image is flushed and closed */
  | { type: "disk-closed" };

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
