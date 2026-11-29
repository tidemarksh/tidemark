// A suspended machine's saved state in the browser's storage: its guest memory (one file: a header, then each 64 KiB
// chunk that is not all zeros, after its index) and the machine's state (the module's own bytes, as they are). Written
// by the device thread when the machine's state was taken, read by the first thread after the machine is built.

import type { SyncAccessHandle } from "@tidemarksh/machine";

export const MEMORY_CHUNK = 64 * 1024;
const MAGIC = new TextEncoder().encode("TMMEM\0\0\x01");
const HEADER = 16;
/** Chunks gathered before one write. */
const BATCH = 64;

function allZero(memory: Uint8Array, from: number, len: number): boolean {
  if ((memory.byteOffset + from) % 4 === 0 && len % 4 === 0) {
    const words = new Int32Array(memory.buffer, memory.byteOffset + from, len / 4);
    for (let k = 0; k < words.length; k++) if (words[k] !== 0) return false;
    return true;
  }
  for (let k = from; k < from + len; k++) if (memory[k] !== 0) return false;
  return true;
}

/** Write guest memory (which may be shared memory) to `file`, without its zero chunks; the bytes written. */
export function writeMemory(file: SyncAccessHandle, memory: Uint8Array): number {
  const header = new Uint8Array(HEADER);
  header.set(MAGIC);
  new DataView(header.buffer).setBigUint64(8, BigInt(memory.length), true);
  file.truncate(0);
  let at = file.write(header, { at: 0 });
  // (copied out of the shared memory: a file takes no shared buffer)
  const batch = new Uint8Array(BATCH * (4 + MEMORY_CHUNK));
  const view = new DataView(batch.buffer);
  let used = 0;
  const flush = () => {
    if (used === 0) return;
    const wrote = file.write(batch.subarray(0, used), { at });
    if (wrote !== used) throw new Error(`the saved memory was cut short (${wrote} of ${used} bytes written)`);
    at += used;
    used = 0;
  };
  for (let index = 0; index * MEMORY_CHUNK < memory.length; index++) {
    const from = index * MEMORY_CHUNK;
    const len = Math.min(MEMORY_CHUNK, memory.length - from);
    if (allZero(memory, from, len)) continue;
    if (used + 4 + len > batch.length) flush();
    view.setUint32(used, index, true);
    batch.set(memory.subarray(from, from + len), used + 4);
    used += 4 + len;
  }
  flush();
  file.flush();
  return at;
}

/** Fill guest memory from `file` (written by `writeMemory` for memory of the same length): zeros, then the chunks. */
export function readMemory(file: SyncAccessHandle, memory: Uint8Array): void {
  const header = new Uint8Array(HEADER);
  if (file.read(header, { at: 0 }) !== HEADER || !MAGIC.every((b, k) => header[k] === b)) {
    throw new Error("the saved memory is not readable");
  }
  const length = Number(new DataView(header.buffer).getBigUint64(8, true));
  if (length !== memory.length) {
    throw new Error(`the saved memory is ${length} bytes, this machine has ${memory.length}`);
  }
  memory.fill(0);
  const size = file.getSize();
  const record = new Uint8Array(4 + MEMORY_CHUNK);
  const view = new DataView(record.buffer);
  for (let at = HEADER; at < size;) {
    const got = file.read(record, { at });
    if (got < 4) throw new Error("the saved memory is cut short");
    const from = view.getUint32(0, true) * MEMORY_CHUNK;
    const len = Math.min(MEMORY_CHUNK, memory.length - from);
    if (len <= 0 || got < 4 + len) throw new Error("the saved memory is cut short or out of place");
    memory.set(record.subarray(4, 4 + len), from);
    at += 4 + len;
  }
}

/** Write `bytes` as the whole of `file`. */
export function writeWhole(file: SyncAccessHandle, bytes: Uint8Array): void {
  file.truncate(0);
  if (file.write(bytes, { at: 0 }) !== bytes.length) throw new Error("the saved state was cut short");
  file.flush();
}

export function readWhole(file: SyncAccessHandle): Uint8Array {
  const out = new Uint8Array(file.getSize());
  if (file.read(out, { at: 0 }) !== out.length) throw new Error("the saved state is cut short");
  return out;
}
