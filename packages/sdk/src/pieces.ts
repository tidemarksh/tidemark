// The SDK's pieces besides machines, the same in a page and in a Node.js program: the machine kinds a site serves,
// the disk tools (on files at places), a password's hash, and the relay (whether it answers, a URL checked or a file
// downloaded through it). Each entry binds them to its platform.

import {
  type FileAt,
  type MachineKind,
  type UrlCheck,
  checkUrl,
  checkUrlThroughRelay,
  fetchThroughRelay,
  testRelay,
} from "@tidemarksh/machine";
import {
  type RawTarget,
  type Tools,
  growImage,
  hashPassword,
  importImage,
  makeDisk,
  makeDiskOver,
  readImageRaw,
} from "@tidemarksh/system";

import { openAssets } from "./kinds.ts";
import type { Platform } from "./platform.ts";

export type { MachineKind, RawTarget, UrlCheck };

/** A relay: its WebSocket URL, and a user name and password if it asks for them. */
export interface Relay {
  url: string;
  user?: string;
  password?: string;
}

/** The disk tools (in a thread of their own, on the served VM module). */
export interface DiskTools {
  /** a new, empty qcow2 disk of `sizeBytes` at `at`: it takes room only as the guest writes to it */
  makeDisk(at: FileAt, sizeBytes: number): Promise<void>;
  /** a new disk at `at` over the image the disk calls `below` (its qcow2 backing file), as large as it */
  makeDiskOver(at: FileAt, sizeBytes: number, below: string): Promise<void>;
  /** a disk at `at` from a raw or qcow2 image (a file, or one at a place); returns its size */
  importImage(
    from: Blob | FileAt,
    at: FileAt,
    options?: { growTo?: number; onProgress?: (done: number, total: number) => void },
  ): Promise<number>;
  /** make the disk at `at` this large (never smaller) */
  growImage(at: FileAt, sizeBytes: number): Promise<void>;
  /** the disk at `at` written as a raw image to `target` (the images it is over read where it holds nothing) */
  readImageRaw(
    at: FileAt,
    below: { file: FileAt; name: string }[],
    target: RawTarget,
    onProgress?: (bytes: number, total: number) => void,
  ): Promise<void>;
  /** a password's SHA-512 crypt hash, as cloud-init takes it */
  hashPassword(password: string): Promise<string>;
}

export interface Pieces {
  /** the machine kinds served at `assets` (by default the SDK's own): the PC kinds, the usual one first, and the light
   *  kinds */
  listKinds: (assets?: string) => Promise<{ kinds: MachineKind[]; lightKinds: MachineKind[] }>;
  diskTools: (assets?: string) => Promise<DiskTools>;
  /** whether the relay answers (and takes its user name and password); throws why not */
  testRelay: (relay: Relay, assets?: string) => Promise<void>;
  /** whether the file at `url` can be fetched directly (its server allows it), and its size */
  checkUrl: (url: string, signal?: AbortSignal) => Promise<UrlCheck>;
  /** the same through the relay */
  checkUrlThroughRelay: (relay: Relay, url: string, assets?: string) => Promise<UrlCheck>;
  /** the file at `url` downloaded through the relay to `at`; returns its size */
  fetchThroughRelay: (
    relay: Relay,
    url: string,
    at: FileAt,
    options?: { assets?: string; onProgress?: (bytes: number, total: number | undefined) => void },
  ) => Promise<number>;
}

const settings = (relay: Relay) => ({ url: relay.url, user: relay.user ?? "", password: relay.password ?? "" });

export function piecesFor(platform: Platform): Pieces {
  const assetsAt = (assets: string | undefined) =>
    openAssets(assets ?? platform.assetsBase(), platform, assets === undefined);
  return {
    async listKinds(assets) {
      const a = await assetsAt(assets);
      return { kinds: a.kinds, lightKinds: a.lightKinds };
    },
    async diskTools(assets) {
      const a = await assetsAt(assets);
      const threads = platform.threads;
      const tools: Tools = threads
        ? {
            wasm: await WebAssembly.compile((await platform.bytes(a.toolsWasm)) as BufferSource),
            thread: () => threads.tools(),
          }
        : a.toolsWasm;
      return {
        makeDisk: (at, size) => makeDisk(tools, at, size),
        makeDiskOver: (at, size, below) => makeDiskOver(tools, at, size, below),
        importImage: (from, at, options) => importImage(tools, from, at, options),
        growImage: (at, size) => growImage(tools, at, size),
        readImageRaw: (at, below, target, onProgress) => readImageRaw(tools, at, below, target, onProgress),
        hashPassword: (password) => hashPassword(tools, password),
      };
    },
    async testRelay(relay, assets) {
      await testRelay((await assetsAt(assets)).downloadWasm, settings(relay));
    },
    checkUrl: (url, signal) => checkUrl(url, signal),
    async checkUrlThroughRelay(relay, url, assets) {
      return checkUrlThroughRelay((await assetsAt(assets)).downloadWasm, settings(relay), url);
    },
    async fetchThroughRelay(relay, url, at, options = {}) {
      return fetchThroughRelay(
        (await assetsAt(options.assets)).downloadWasm,
        settings(relay),
        url,
        at,
        options.onProgress,
      );
    },
  };
}
