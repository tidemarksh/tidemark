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
