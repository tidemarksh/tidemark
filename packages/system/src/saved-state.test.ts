import { describe, expect, it } from "vite-plus/test";

import { MEMORY_CHUNK, readMemory, readWhole, writeMemory, writeWhole } from "./saved-state.ts";
import type { SyncAccessHandle } from "@tidemarksh/machine";

/** A file in memory, as the browser's synchronous handle behaves. */
function memoryFile(): SyncAccessHandle & { bytes(): Uint8Array } {
  let data = new Uint8Array(0);
  const grow = (n: number) => {
    if (n <= data.length) return;
    const next = new Uint8Array(n);
    next.set(data);
    data = next;
  };
  return {
    read(buffer, options) {
      const at = options?.at ?? 0;
      const into = new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
      const n = Math.max(0, Math.min(into.length, data.length - at));
      into.set(data.subarray(at, at + n));
      return n;
    },
    write(buffer, options) {
      const at = options?.at ?? 0;
      const from = new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
      grow(at + from.length);
      data.set(from, at);
      return from.length;
    },
    getSize: () => data.length,
    truncate(size) {
      data = data.slice(0, size);
    },
    flush() {},
    close() {},
    bytes: () => data,
  };
}

describe("saved memory", () => {
  it("keeps the non-zero chunks only, and reads back exactly", () => {
    const memory = new Uint8Array(new SharedArrayBuffer(10 * MEMORY_CHUNK + 1000));
    memory[5] = 1;
    memory[3 * MEMORY_CHUNK + 7] = 0x80;
    memory.fill(0xab, 9 * MEMORY_CHUNK);
    const file = memoryFile();
    const written = writeMemory(file, memory);
    // the header, then 4 chunks (one of them the short last one), each after its index
    expect(written).toBe(16 + 3 * (4 + MEMORY_CHUNK) + (4 + 1000));
    // what was there before (what booting the machine left) does not survive
    const back = new Uint8Array(memory.length).fill(0x55);
    readMemory(file, back);
    expect(back).toEqual(new Uint8Array(memory.buffer.slice(0)));
  });

  it("refuses memory of another size, and a file that is not one", () => {
    const file = memoryFile();
    writeMemory(file, new Uint8Array(2 * MEMORY_CHUNK));
    expect(() => readMemory(file, new Uint8Array(4 * MEMORY_CHUNK))).toThrow(/this machine has/);
    const other = memoryFile();
    writeWhole(other, new TextEncoder().encode("not memory at all"));
    expect(() => readMemory(other, new Uint8Array(MEMORY_CHUNK))).toThrow(/not readable/);
    expect(new TextDecoder().decode(readWhole(other))).toBe("not memory at all");
  });
});
