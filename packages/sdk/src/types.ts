// The SDK's public types: what a page or a Node.js program builds a machine from, and what it does with one.

import type { GuestConnection } from "@tidemarksh/machine";

import type { ExecOptions, ExecResult } from "./agent.ts";

/** A machine kind, as its `machine.json` names it: `x86_64-q35`, `aarch64-virt`, `riscv64-virt`, `x86_64-light`,
 *  `aarch64-light`, `riscv64-light`. */
export type MachineKind = string;

/** Where a disk's bytes come from: a URL (fetched, through the relay when its server does not allow the page), a
 *  file or bytes the program has, or a disk kept by an earlier machine (its id in the browser's storage). */
export type DiskSource = string | Blob | Uint8Array | { saved: string };

export interface DiskOptions {
  image: DiskSource;
  /** grow the disk to this size (the guest grows its file system: cloud-init does on boot) */
  sizeGib?: number;
  readOnly?: boolean;
  /** in a program: the disk's file, made from the image the first time and kept (used as it is when it exists) */
  keepAt?: string;
}

export interface CloudInitOptions {
  user?: string;
  password?: string;
  sshKeys?: string[];
  /** written as given; the rest are made from the user, password and keys */
  userData?: string;
  metaData?: string;
  networkConfig?: string;
}

export interface MachineOptions {
  kind: MachineKind;
  cpus?: number;
  memoryMib?: number;
  /** a CPU model the kind offers (`x86-64-v2` by default on x86-64) */
  cpuModel?: string;
  disks?: DiskOptions[];
  /** CD/DVD images, one drive each */
  cds?: DiskSource[];
  cloudInit?: CloudInitOptions;
  /** none: the terminal only */
  screen?: "vga" | "virtio" | "virgl" | null;
  /** the relay's WebSocket URL (`wss://...`); none: the guest has no internet */
  relay?: string;
  /** where the kinds' modules, firmware and kernels are served from */
  assets?: string;
  /** in a program: a directory for the machine's saved state. suspend() saves it there, and start() resumes from it
   *  when it is there (once: the disks go on from that moment, so the state goes when it is used) */
  keepStateAt?: string;
}

/** A prepared machine (`tidemark prepare`), in a page: made as its machine.json says (its kind, CPUs, memory, disk,
 *  network), it resumes where it was prepared. */
export interface PreparedOptions {
  /** the URL of the directory of its machine.json */
  prepared: string;
  /** the machine's name in the browser's storage: one of this name is that machine again */
  name?: string;
  relay?: string;
  assets?: string;
}

export type MachineState =
  | "stopped"
  | "starting"
  | "running"
  | "paused"
  | "suspending"
  | "suspended"
  | "stopping"
  | "error";

/** A terminal the machine's console is shown in: xterm.js's `Terminal` has these. */
export interface TerminalLike {
  write(data: Uint8Array | string): void;
  onData(listener: (data: string) => void): { dispose(): void };
  readonly cols?: number;
  readonly rows?: number;
}

/** A TCP port of the guest, reached from the page. */
export interface GuestPort {
  /** HTTP to the port's server (one request a connection) */
  fetch(path: string, init?: RequestInit): Promise<Response>;
  /** a TCP connection to it */
  connect(): Promise<GuestConnection>;
}

export interface MachineEvents {
  state: MachineState;
  /** what the guest wrote on its console */
  console: Uint8Array;
  /** the machine's log, a line at a time */
  log: string;
}

export interface Machine {
  readonly kind: MachineKind;
  readonly state: MachineState;
  start(): Promise<void>;
  /** the power button: the guest shuts itself down */
  shutdown(): Promise<void>;
  /** at once, as the power cord pulled */
  stop(): void;
  pause(): void;
  resume(): void;
  /** save the machine's state and stop; `start` goes on from it */
  suspend(): Promise<void>;

  /** show the console in a terminal; returns a function that detaches it */
  attachTerminal(terminal: TerminalLike): () => void;
  /** show the screen on a canvas, with the keyboard and the pointer; returns a function that detaches it */
  attachScreen(canvas: HTMLCanvasElement): () => void;

  /** run a program in the guest (through its QEMU guest agent) and wait until it ends */
  exec(path: string, args?: string[], options?: ExecOptions): Promise<ExecResult>;
  readFile(path: string): Promise<Uint8Array>;
  writeFile(path: string, data: Uint8Array | string): Promise<void>;

  port(number: number): GuestPort;

  on<E extends keyof MachineEvents>(event: E, listener: (value: MachineEvents[E]) => void): () => void;
  /** stop it and let go of everything it holds */
  dispose(): void;
}
