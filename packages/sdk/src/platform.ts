// What differs between a page and a Node.js program, for the SDK's one implementation of machines: where a machine's
// own files and fetched images go, how files at places are read and written from the program's thread, how a served
// file is read, how a URL is fetched, the threads, and the network a machine has when the program names none. The
// SDK's entries choose one (`webPlatform`, `nodePlatform`); the rest of the SDK is the same in both.

import type { FileAt, LightFiles, MachineKind } from "@tidemarksh/machine";
import type { Spawn } from "@tidemarksh/user";

import type { NetOptions } from "./types.ts";

export interface Platform {
  /** a string the program gives as an image may be a path of the file system (a program's), else it is a URL */
  readonly paths: boolean;
  /** where the kinds' modules, firmware and kernels are when the program says nowhere */
  assetsBase(): string;
  /** the files a light kind runs on, from those below the assets' base (the npm package's kernels are elsewhere) */
  lightFiles(kind: MachineKind, below: LightFiles, own: boolean): LightFiles;
  /** a served file's bytes (a module, a kinds' list) */
  bytes(url: string): Promise<Uint8Array>;
  /** a machine's own file (it goes with the machine: `removeScratch`) */
  scratch(machine: string, name: string): FileAt;
  removeScratch(machine: string): Promise<void>;
  /** where an image fetched from a URL is kept, by a name made from the URL (fetched once) */
  cache(name: string): FileAt;
  exists(at: FileAt): Promise<boolean>;
  /** the first `n` bytes of a file (fewer if it is shorter) */
  head(at: FileAt, n: number): Promise<Uint8Array>;
  size(at: FileAt): Promise<number>;
  read(at: FileAt): Promise<Uint8Array>;
  write(at: FileAt, data: Blob | Uint8Array | ReadableStream<Uint8Array>): Promise<void>;
  /** the file at `url` to `at`: directly, or (a page, a server that does not allow it) through `relay` */
  fetchTo(url: string, at: FileAt, relay: string | null, downloadWasm: string): Promise<void>;
  /** the network a machine has when the program names none */
  readonly net: NetOptions;
  /** a PC machine's thread, and the disk tools' (a page's: none given, they start their own Web Workers, which a
   *  bundler sees) */
  threads?: { machine(): Worker; tools(): Worker };
  /** a light machine's threads (a page's: none given, the same) */
  spawn?: Spawn;
  /** the bytes of a machine's modules (a page's: none given, the machines fetch and compile them as they stream) */
  moduleBytes?: (url: string) => Promise<Uint8Array>;
}
