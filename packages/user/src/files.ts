// Files a machine's thread reads and writes whole, by offset, at their places (`@tidemarksh/machine`'s `openFile`: OPFS
// in a browser, the file system in Node.js). For the machine's saved state (Suspend: its memory and its devices',
// cpu.ts).

import { type FileAt, openFile as open } from "@tidemarksh/machine";

export interface File {
  size(): number;
  /** `into.length` bytes at `offset` (false: they could not all be read) */
  read(offset: number, into: Uint8Array): boolean;
  write(offset: number, from: Uint8Array): boolean;
  truncate(size: number): void;
  close(): void;
}

/** The file at `at`, made if `create` (with its directories). */
export async function openFile(at: FileAt, create = false): Promise<File> {
  const h = await open(at, { create });
  return {
    size: () => h.getSize(),
    read: (offset, into) => h.read(into, { at: offset }) === into.length,
    write: (offset, from) => h.write(from, { at: offset }) === from.length,
    truncate: (size) => h.truncate(size),
    close: () => {
      h.flush();
      h.close();
    },
  };
}

/** The pieces of a saved machine's state file: its header (JSON) and the devices' state. */
export interface SavedState {
  version: 2;
  /** the machine's clock when it was saved (ns), its CPUs and its memory's size */
  clock: string;
  cpus: number;
  bytes: number;
  /** the memory file holds the memory's pieces of `PIECE` bytes that are not zeros, one after another: their
   *  numbers (the rest are zeros) */
  pieces: number[];
}

/** The size of a piece of saved memory. */
export const PIECE = 1 << 20;

/** The state file: the header's length (32-bit little-endian), the header, the devices' state. */
export function packState(header: SavedState, devices: Uint8Array): Uint8Array {
  const h = new TextEncoder().encode(JSON.stringify(header));
  const out = new Uint8Array(4 + h.length + devices.length);
  new DataView(out.buffer).setUint32(0, h.length, true);
  out.set(h, 4);
  out.set(devices, 4 + h.length);
  return out;
}

export function unpackState(bytes: Uint8Array): { header: SavedState; devices: Uint8Array } {
  const n = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0, true);
  const header = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + n))) as SavedState;
  if (header.version !== 2) throw new Error(`a saved state of version ${String(header.version)}`);
  return { header, devices: bytes.subarray(4 + n) };
}
