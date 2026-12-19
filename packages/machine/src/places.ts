// What a machine runs on besides its configuration and its modules: where its files are (its drives' images, its
// firmware's variables, its saved state), the networks its cards are plugged into, and what keeps what the machine
// hands back (the networks' leases, that it was saved, that it went on from what was saved). The machines of both
// products (`@tidemarksh/system`, `@tidemarksh/user`) take this; what answers it is the caller's (the SDK's places
// for a machine made from its options).

import type { FileAt } from "./file.ts";
import type { NetworkStart } from "@tidemarksh/net";

/** A drive's image: its file and its size. */
export interface ImagePlace {
  file: FileAt;
  bytes: number;
}

/** An image a disk is over, named as the disks name it; a copy of the file at `remote.url`, filled as it is read. */
export interface ImageBelow extends ImagePlace {
  name: string;
  remote?: { url: string; size: number; fetched: FileAt };
}

export interface Drives {
  disks: ImagePlace[];
  /** the images the disks are over, and theirs */
  below: ImageBelow[];
  /** the CD/DVD drives: an image, or none in the drive */
  cds: (ImagePlace | null)[];
}

export interface MachinePlaces {
  /** the images of the machine's drives */
  drives(): Promise<Drives>;
  /** a kernel booted directly and its initial RAM disk (the configuration's `kernelBoot`) */
  bootFiles(): Promise<{ kernel: Uint8Array; initrd: Uint8Array | null }>;
  /** the place of the firmware's variable store, and what is in it: made from `empty` the first time */
  variables(empty: Uint8Array): Promise<{ at: FileAt; bytes: Uint8Array }>;
  /** where Suspend writes the machine's memory, its devices' state, and a VirGL GPU's renderer's contents (none: the
   *  machine cannot be saved) */
  readonly saveAt: { memory: FileAt; state: FileAt; gpu: FileAt } | null;
  /** the machine's saved state and where its memory (and its GPU renderer's contents) are, if it is to go on from
   *  them */
  savedState(): Promise<{ state: Uint8Array; memory: FileAt; memoryBytes?: Uint8Array; gpu?: FileAt } | null>;
  /** the machine was saved and stopped */
  saved(): Promise<void>;
  /** the machine went on from its saved state: it is not to be used again */
  resumed(): Promise<void>;
  /** the networks of these ids, with their leases */
  networks(ids: string[]): Promise<NetworkStart[]>;
  /** a network's leases changed */
  keepLeases(network: string, leases: Uint8Array): void;
}

/** The names of a saved machine's files (as machines have kept them): its memory and its devices' state. */
export const SUSPEND_FILES = { memory: "suspend-memory", state: "suspend-state", gpu: "suspend-memory.gpu" } as const;
