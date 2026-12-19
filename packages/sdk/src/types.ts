// The SDK's public types: what a page or a Node.js program builds a machine from, and what it does with one.

import type { BootDevice, FileAt, FwCfgItem, GuestConnection, GuestDatagrams, RelayLink } from "@tidemarksh/machine";

import type { ExecOptions, ExecResult } from "./agent.ts";

/** A machine kind, as its `machine.json` names it: `x86_64-q35`, `aarch64-virt`, `riscv64-virt`, `x86_64-light`,
 *  `aarch64-light`, `riscv64-light`. */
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

/** A disk file at a place, and the images it is over (its qcow2 backing files, by the names it gives them). */
export interface DiskFile {
  file: FileAt;
  /** `remote`: an image that is a copy of the file at its URL, filled as it is read (`fetched` marks the pieces) */
  over?: { name: string; file: FileAt; remote?: { url: string; size: number; fetched: FileAt } }[];
}

/** A disk: one made from an image, a disk file at a place, or one with the images it is over. */
export type DiskOption = DiskOptions | FileAt | DiskFile;

export interface CloudInitOptions {
  user?: string;
  password?: string;
  /** the password's crypt hash, as cloud-init takes it (instead of `password`) */
  passwordHash?: string;
  /** add the guest agent to the user-data made from the fields (what exec, readFile and writeFile use; by default
   *  yes) */
  agent?: boolean;
  sshKeys?: string[];
  /** written as given; the rest are made from the user, password and keys */
  userData?: string;
  metaData?: string;
  networkConfig?: string;
  vendorData?: string;
}

/** The machine's network to the internet: through a relay (a page needs one), straight through the host's sockets
 *  (a program), or none. */
export type NetOptions = { relay: string; user?: string; password?: string } | { direct: true } | null;

/** A network machines' cards are plugged into: machines on the network of one id (in this browser's tabs, or this
 *  program) reach each other. Its subnet; DHCP, DNS and the gateway at .1 (`services`, by default); the internet
 *  through the machine's `net` (`internet`, by default); the DHCP leases it starts with, and what keeps them. */
export interface NetworkOptions {
  id: string;
  subnet: string;
  services?: boolean;
  internet?: boolean;
  leases?: Uint8Array;
  keepLeases?: (leases: Uint8Array) => void;
}

/** A saved machine: its devices' state, and where its memory was written. `restore` goes on from it, with the same
 *  disks as they were left. */
export interface Snapshot {
  state: Uint8Array;
  memory: FileAt;
  /** Optional already-decompressed sparse memory buffer (used by `prepared()` on cold visits to boot straight from RAM while persisting to OPFS in the background). */
  memoryBytes?: Uint8Array;
  /** a VirGL GPU's renderer's contents (written only if the guest used its 3D) */
  gpu?: FileAt;
}

export interface MachineOptions {
  kind: MachineKind;
  /** the machine's identity: its SMBIOS UUID and cloud-init's instance-id (by default a new one: a machine that
   *  starts again from the same disk should keep it, or cloud-init sets the guest up again) */
  uuid?: string;
  /** the guest's host name cloud-init sets (by default made from the kind) */
  hostname?: string;
  cpus?: number;
  memoryMib?: number;
  /** a CPU model the kind offers (`x86-64-v2` by default on x86-64) */
  cpuModel?: string;
  disks?: DiskOption[];
  /** CD/DVD drives, each with an image or none */
  cds?: (ImageSource | null)[];
  /** the firmware (PC kinds: UEFI by default, or BIOS) */
  firmware?: "uefi" | "bios";
  /** CPU features added to the model */
  cpuFeatures?: string[];
  /** boot a kernel directly (instead of the firmware's boot from the disks) */
  kernelBoot?: { kernel: ImageSource; initrd?: ImageSource | null; cmdline?: string };
  /** the kernel's command line: a light machine's (instead of its own: the first disk's first partition as the root,
   *  its console), or a kernel booted directly's */
  cmdline?: string;
  /** files the guest finds through fw_cfg, the SMBIOS strings (type 11), the firmware's boot order */
  fwCfg?: FwCfgItem[];
  smbiosStrings?: string[];
  bootOrder?: BootDevice[];
  cloudInit?: CloudInitOptions;
  /** none: the terminal only */
  screen?: "vga" | "virtio" | "virgl" | null;
  /** the network to the internet (by default none in a page, the host's sockets in a program) */
  net?: NetOptions;
  /** the network card's MAC address and its network's subnet (by default 52:54:00:12:34:56 on a network of the
   *  machine's own, 10.0.2.0/24) */
  nic?: { mac?: string; subnet?: string };
  /** the network cards and their networks (instead of `nic`: none, one, or several) */
  nics?: { mac: string; network: NetworkOptions }[];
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

/** A port of the guest, reached from the page. */
export interface GuestPort {
  /** HTTP to the port's TCP server (one request a connection; `init.signal` gives up on it) */
  fetch(path: string, init?: RequestInit): Promise<Response>;
  /** a TCP connection to it */
  connect(): Promise<GuestConnection>;
  /** UDP datagrams to and from it */
  udp(): Promise<GuestDatagrams>;
}

export interface MachineEvents {
  state: MachineState;
  /** what the guest wrote on its console */
  console: Uint8Array;
  /** the machine's log, a line at a time */
  log: string;
  /** the link to the relay (none: the machine has no relay, or does not run) */
  relay: RelayLink | null;
  /** the machine went on from the snapshot it was made with: the snapshot is not to be used again */
  restored: true;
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
  /** the reset button */
  reset(): void;
  /** Ctrl+Alt+Del on the keyboard */
  ctrlAltDel(): void;
  /** the link to the relay now */
  readonly relay: RelayLink | null;

  /** show the console in a terminal; returns a function that detaches it */
  attachTerminal(terminal: TerminalLike): () => void;
  /** show the screen on a canvas, with the keyboard and the pointer; returns a function that detaches it */
  attachScreen(canvas: HTMLCanvasElement): () => void;
  /** ask the guest to show its screen at this size (a virtio GPU's guest follows it) */
  requestScreenSize(width: number, height: number): void;
  /** the screen as a PNG image */
  screenshot(): Promise<Blob>;
  /** the terminal's size changed */
  resizeTerminal(columns: number, rows: number): void;

  /** run a program in the guest (through its QEMU guest agent) and wait until it ends */
  exec(path: string, args?: string[], options?: ExecOptions): Promise<ExecResult>;
  readFile(path: string): Promise<Uint8Array>;
  writeFile(path: string, data: Uint8Array | string): Promise<void>;

  port(number: number): GuestPort;

  on<E extends keyof MachineEvents>(event: E, listener: (value: MachineEvents[E]) => void): () => void;
  /** stop it and let go of everything it holds */
  dispose(): void;
}
