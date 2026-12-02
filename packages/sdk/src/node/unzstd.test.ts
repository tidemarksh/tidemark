// zstd's decoder module (target/modules/tidemark-unzstd.wasm, `cargo xtask wasm user` builds it) as the SDK uses it
// for a prepared machine's saved memory: what `tidemark prepare` compresses decodes to the same bytes; a stream cut
// short is an error.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { constants, zstdCompressSync } from "node:zlib";

import { describe, expect, test } from "vite-plus/test";

import { UNZSTD_WINDOW_LOG, unzstd } from "../unzstd.ts";

const MODULE = join(import.meta.dirname, "../../../../target/modules/tidemark-unzstd.wasm");

/** Bytes as a memory has them: runs of zeros, repeats far apart (beyond gzip's window), and noise. */
function memoryLike(): Uint8Array {
  const out = new Uint8Array(24 << 20);
  let x = 12345;
  const page = new Uint8Array(1 << 20).map(() => ((x = (x * 1103515245 + 12345) >>> 0), x >>> 24));
  out.set(page, 1 << 20);
  out.set(page, 20 << 20);
  for (let k = 8 << 20; k < 9 << 20; k++) out[k] = k % 7;
  return out;
}

async function decode(compressed: Uint8Array): Promise<Uint8Array> {
  const decoder = await unzstd(readFileSync(MODULE));
  const pieces: Uint8Array[] = [];
  const source = new ReadableStream<Uint8Array>({
    start(controller) {
      // (in uneven pieces, as a response comes)
      for (let at = 0; at < compressed.length; at += 300_001) controller.enqueue(compressed.subarray(at, at + 300_001));
      controller.close();
    },
  });
  for await (const piece of source.pipeThrough(decoder)) pieces.push(piece);
  const out = new Uint8Array(pieces.reduce((n, p) => n + p.length, 0));
  pieces.reduce((at, p) => (out.set(p, at), at + p.length), 0);
  return out;
}

describe.skipIf(!existsSync(MODULE))("unzstd (zstd's decoder module)", () => {
  const data = memoryLike();
  const compressed = zstdCompressSync(data, {
    params: {
      [constants.ZSTD_c_compressionLevel]: 3,
      [constants.ZSTD_c_windowLog]: UNZSTD_WINDOW_LOG,
      [constants.ZSTD_c_enableLongDistanceMatching]: 1,
    },
  });

  test("decodes what prepare compresses, with its long window", async () => {
    const out = await decode(compressed);
    expect(out.length).toBe(data.length);
    expect(Buffer.compare(out, data)).toBe(0);
  });

  test("refuses a stream cut short", async () => {
    await expect(decode(compressed.subarray(0, compressed.length - 1000))).rejects.toThrow(/cut short/);
  });
});
