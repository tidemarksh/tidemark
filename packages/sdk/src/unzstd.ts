// zstd's decoder (target/modules/tidemark-unzstd.wasm: zstd's own C, no imports) as a stream: a prepared machine's
// saved memory comes compressed with a long window, which no browser decodes by itself.

/** The decoder's window: the most a frame may refer back (2^27 bytes, as `tidemark prepare` compresses with). */
export const UNZSTD_WINDOW_LOG = 27;

interface Decoder {
  memory: WebAssembly.Memory;
  unzstd_new(windowLog: number): number;
  unzstd_input(): number;
  unzstd_input_room(): number;
  unzstd_output(): number;
  unzstd_feed(n: number): void;
  unzstd_run(): number;
  unzstd_finished(): number;
  unzstd_end(): void;
}

/** What the zstd bytes coming in decode to, with the decoder module's bytes `wasm`. */
export async function unzstd(wasm: Uint8Array): Promise<TransformStream<Uint8Array, Uint8Array>> {
  const { instance } = await WebAssembly.instantiate(new Uint8Array(wasm), {});
  const x = instance.exports as unknown as Decoder;
  if (x.unzstd_new(UNZSTD_WINDOW_LOG) !== 0) throw new Error("the zstd decoder could not start");
  const room = x.unzstd_input_room();
  return new TransformStream<Uint8Array, Uint8Array>({
    transform(chunk, controller) {
      for (let at = 0; at < chunk.length; at += room) {
        const piece = chunk.subarray(at, at + room);
        new Uint8Array(x.memory.buffer, x.unzstd_input(), piece.length).set(piece);
        x.unzstd_feed(piece.length);
        for (;;) {
          const n = x.unzstd_run();
          if (n < 0) throw new Error("not zstd, or broken");
          if (n === 0) break;
          // (a copy: the decoder writes its next bytes in the same place)
          controller.enqueue(new Uint8Array(x.memory.buffer, x.unzstd_output(), n).slice());
        }
      }
    },
    flush() {
      const whole = x.unzstd_finished() === 1;
      x.unzstd_end();
      if (!whole) throw new Error("the zstd stream is cut short");
    },
  });
}

function allocBuffer(bytes: number): Uint8Array {
  const buf = typeof SharedArrayBuffer !== "undefined" ? new SharedArrayBuffer(bytes) : new ArrayBuffer(bytes);
  return new Uint8Array(buf);
}

/** Decompress a zstd `ReadableStream` directly into a single SharedArrayBuffer-backed `Uint8Array` (zero TransformStream copies, zero OPFS stall). */
export async function unzstdToShared(
  wasm: Uint8Array,
  stream: ReadableStream<Uint8Array>,
  expectedBytes: number,
): Promise<Uint8Array> {
  const { instance } = await WebAssembly.instantiate(new Uint8Array(wasm), {});
  const x = instance.exports as unknown as Decoder;
  if (x.unzstd_new(UNZSTD_WINDOW_LOG) !== 0) throw new Error("the zstd decoder could not start");
  const room = x.unzstd_input_room();
  let out = allocBuffer(Math.max(expectedBytes, 1 << 20));
  let pos = 0;

  const ensure = (need: number) => {
    if (pos + need <= out.length) return;
    const grown = allocBuffer(Math.max(out.length * 2, pos + need));
    grown.set(out.subarray(0, pos));
    out = grown;
  };

  const reader = stream.getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      for (let at = 0; at < value.length; at += room) {
        const piece = value.subarray(at, at + room);
        new Uint8Array(x.memory.buffer, x.unzstd_input(), piece.length).set(piece);
        x.unzstd_feed(piece.length);
        for (;;) {
          const n = x.unzstd_run();
          if (n < 0) throw new Error("not zstd, or broken");
          if (n === 0) break;
          ensure(n);
          out.set(new Uint8Array(x.memory.buffer, x.unzstd_output(), n), pos);
          pos += n;
        }
      }
    }
    const whole = x.unzstd_finished() === 1;
    if (!whole) throw new Error("the zstd stream is cut short");
    return out.subarray(0, pos);
  } finally {
    x.unzstd_end();
    reader.releaseLock();
  }
}

/** Collect an already-decompressed `ReadableStream` into a single SharedArrayBuffer-backed `Uint8Array`. */
export async function streamToShared(stream: ReadableStream<Uint8Array>, expectedBytes: number): Promise<Uint8Array> {
  let out = allocBuffer(Math.max(expectedBytes, 1 << 20));
  let pos = 0;
  const reader = stream.getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (pos + value.length > out.length) {
        const grown = allocBuffer(Math.max(out.length * 2, pos + value.length));
        grown.set(out.subarray(0, pos));
        out = grown;
      }
      out.set(value, pos);
      pos += value.length;
    }
    return out.subarray(0, pos);
  } finally {
    reader.releaseLock();
  }
}
