// The SDK's public types: what a page or a Node.js program builds a machine from, and what it does with one.

import type { FileAt, GuestConnection } from "@tidemarksh/machine";

import type { ExecOptions, ExecResult } from "./agent.ts";

/** A machine kind, as its `machine.json` names it: `x86_64-q35`, `aarch64-virt`, `x86_64-light`, `aarch64-light`. */
export type MachineKind = string;

export type { FileAt } from "@tidemarksh/machine";

/** Where an image's bytes come from: a URL (fetched once and kept: through the relay when its server does not allow
 *  the page), bytes or a file the program has, or a file at a place (`opfs()` in a page, `file()` in a program). */
export type ImageSource = string | Blob | Uint8Array | FileAt;

/** A disk made from an image: a disk over it (a qcow2 image, which is only read) or a copy of it (a raw one). */
export interface DiskOptions {
  image: ImageSource;
  /** grow the disk to this size (the guest grows its file system: cloud-init does on boot) */
  sizeGib?: number;
  /** where the disk is kept: made the first time, used as it is when it is there (none: a disk of the machine's own,
   *  which goes with it) */
  at?: FileAt;
  /** read the image from its URL as the guest reads it (HTTP ranges, in a page), instead of fetching it whole first */
  lazy?: boolean;
}

/** A disk: one made from an image, or a disk file at a place (one that is over no other image). */
export type DiskOption = DiskOptions | FileAt;

export interface CloudInitOptions {
  user?: string;
  password?: string;
  sshKeys?: string[];
  /** written as given; the rest are made from the user, password and keys */
  userData?: string;
  metaData?: string;
  networkConfig?: string;
}

/** The machine's network to the internet: through a relay (a page needs one), straight through the host's sockets
 *  (a program), or none. */
export type NetOptions = { relay: string } | { direct: true } | null;

/** A saved machine: its devices' state, and where its memory was written. `restore` goes on from it, with the same
 *  disks as they were left. */
export interface Snapshot {
  state: Uint8Array;
  memory: FileAt;
}

export interface MachineOptions {
  kind: MachineKind;
  cpus?: number;
  memoryMib?: number;
  /** a CPU model the kind offers (`x86-64-v2` by default on x86-64) */
  cpuModel?: string;
  disks?: DiskOption[];
  /** CD/DVD images, one drive each */
  cds?: ImageSource[];
  cloudInit?: CloudInitOptions;
  /** none: the terminal only */
  screen?: "vga" | "virtio" | "virgl" | null;
  /** the network to the internet (by default none in a page, the host's sockets in a program) */
  net?: NetOptions;
  /** the network card's MAC address and its network's subnet (by default 52:54:00:12:34:56 on 10.0.2.0/24) */
  nic?: { mac?: string; subnet?: string };
  /** where the kinds' modules, firmware and kernels are served from */
  assets?: string;
  /** where Suspend writes the machine's memory (by default a file of the machine's own, which goes with it) */
  saveAt?: FileAt;
  /** where the firmware keeps its variables (by default a file of the machine's own) */
  varsAt?: FileAt;
  /** go on from a saved machine */
  restore?: Snapshot;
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
  /** save the machine and stop: the snapshot `restore` goes on from */
  suspend(): Promise<Snapshot>;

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
