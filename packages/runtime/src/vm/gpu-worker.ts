/// <reference lib="webworker" />
// A VirGL GPU's renderer: virglrenderer, built to wasm by `cargo xtask third-party`
// (packages/webui/public/third_party/virglrenderer/), on a WebGL2 context of this worker's own canvas and on the VM's own memory. The
// device (crates/devices/src/virtio/gpu/virgl.rs) puts the guest's 3D commands into a ring in that memory; this worker
// runs them in order, says which fences passed, fills the capability sets the guest asks for, and sends each flushed
// scanout to the page as a picture.

import type { GpuMessage, GpuStart } from "./shared.ts";

const scope = self as unknown as DedicatedWorkerGlobalScope;
const post = (message: GpuMessage, transfer: Transferable[] = []) => scope.postMessage(message, transfer);

type WaitAsync = (
  array: Int32Array,
  index: number,
  value: number,
  timeout: number,
) => { async: false; value: string } | { async: true; value: Promise<string> };
const waitAsync = (Atomics as unknown as { waitAsync?: WaitAsync }).waitAsync;

/** The link's words (the device's `link` module). */
const LINK = {
  RING_ADDR: 0,
  RING_SIZE: 1,
  HEAD: 2,
  TAIL: 3,
  DOORBELL: 4,
  STATE: 5,
  CAPS_ADDR: 6,
  CAPS_SIZE: 7,
  FENCE_DONE: 8,
  CURSOR_ADDR: 9,
  CURSOR_SHAPE: 10,
  WORDS: 16,
} as const;

/** The ring's ops (the device's `op` module). */
const OP = {
  WRAP: 0,
  CTX_CREATE: 1,
  CTX_DESTROY: 2,
  CTX_ATTACH: 3,
  CTX_DETACH: 4,
  RESOURCE_CREATE: 5,
  RESOURCE_UNREF: 6,
  ATTACH_BACKING: 7,
  DETACH_BACKING: 8,
  TRANSFER_TO_HOST: 9,
  TRANSFER_FROM_HOST: 10,
  SUBMIT: 11,
  SCANOUT: 13,
  FLUSH: 14,
  CURSOR: 15,
  RESET: 16,
} as const;

/** A record's header: length, op, fenced, fence, the fence's context; the op's words follow. */
const RECORD = 20;

/** The shortest time between two pictures sent to the page (it shows them at the display's rate): a scanout flushed
 *  sooner waits, and the last one is always sent. */
const PRESENT_MS = 8;

/** The renderer's functions this worker calls (its exports, an underscore before each name). */
interface Renderer {
  _tm_virgl_init(): number;
  _tm_virgl_base(): number;
  _tm_virgl_end(): number;
  _tm_virgl_take_fences(out: number, max: number): number;
  _tm_virgl_present(id: number, x: number, y: number, width: number, height: number): number;
  _tm_virgl_log_level(level: number): void;
  _tm_virgl_switch_stats(out: number): void;
  _virgl_renderer_poll(): void;
  _virgl_renderer_get_cap_set(set: number, maxVersion: number, maxSize: number): void;
  _virgl_renderer_fill_caps(set: number, version: number, caps: number): void;
  _virgl_renderer_context_create(ctx: number, nameLength: number, name: number): number;
  _virgl_renderer_context_destroy(ctx: number): void;
  _virgl_renderer_resource_create(args: number, iov: number, count: number): number;
  _virgl_renderer_resource_unref(id: number): void;
  _virgl_renderer_resource_attach_iov(id: number, iov: number, count: number): number;
  _virgl_renderer_resource_detach_iov(id: number, iov: number, count: number): void;
  _virgl_renderer_ctx_attach_resource(ctx: number, id: number): void;
  _virgl_renderer_ctx_detach_resource(ctx: number, id: number): void;
  _virgl_renderer_submit_cmd(buffer: number, ctx: number, dwords: number): number;
  _virgl_renderer_transfer_read_iov(
    id: number,
    ctx: number,
    level: number,
    stride: number,
    layerStride: number,
    box: number,
    offset: bigint,
    iov: number,
    count: number,
  ): number;
  _virgl_renderer_transfer_write_iov(
    id: number,
    ctx: number,
    level: number,
    stride: number,
    layerStride: number,
    box: number,
    offset: bigint,
    iov: number,
    count: number,
  ): number;
  _virgl_renderer_create_fence(fence: number, ctx: number): number;
  _virgl_renderer_get_cursor_data(id: number, width: number, height: number): number;
  _virgl_renderer_reset(): void;
  _malloc(bytes: number): number;
  _free(ptr: number): void;
}

scope.onmessage = async (event: MessageEvent<GpuStart>) => {
  const start = event.data;
  const memory = start.memory;
  // (views of a shared memory stay valid when it grows; the link, the ring and the renderer's room are below its
  // size now)
  const words = new Int32Array(memory.buffer, start.link, LINK.WORDS);
  const word = (k: number) => Atomics.load(words, k) >>> 0;
  const log = (text: string) => {
    post({ type: "log", text });
    // (with the debug flags, the whole of it also on the console: the machine's log keeps the last lines only)
    if (start.debug !== null) console.log(text);
  };
  const fail = (why: string) => {
    log(`3D: ${why}`);
    Atomics.store(words, LINK.STATE, 2);
  };
  let r: Renderer;
  const canvas = new OffscreenCanvas(1280, 800);
  try {
    const url = new URL(start.renderer, location.origin).href;
    const factory = (await import(/* @vite-ignore */ url)).default as (m: object) => Promise<Renderer>;
    r = await factory({
      wasmMemory: memory,
      canvas,
      locateFile: (file: string) => new URL(file, url).href,
      print: (text: string) => log(text),
      printErr: (text: string) => log(text),
      vrendDebug: start.debug ?? "",
    });
    if (start.debug !== null) r._tm_virgl_log_level(0);
  } catch (error) {
    fail(`the renderer could not be loaded (build it with \`cargo xtask third-party\`): ${String(error)}`);
    return;
  }
  if (memory.buffer.byteLength < r._tm_virgl_end()) {
    fail("the machine's memory does not leave the renderer its room");
    return;
  }
  const init = r._tm_virgl_init();
  if (init !== 0) {
    fail(`the renderer could not start on WebGL2 (${init})`);
    return;
  }
  // the capability sets: each one's version and size, then the sets (the device's `capset`)
  const capsAt = word(LINK.CAPS_ADDR);
  const capsWords = new Uint32Array(memory.buffer, capsAt, word(LINK.CAPS_SIZE) / 4);
  const scratch = r._malloc(4096);
  let next = 4;
  for (const set of [1, 2]) {
    r._virgl_renderer_get_cap_set(set, scratch, scratch + 4);
    const [version, size] = new Uint32Array(memory.buffer, scratch, 2);
    if (next + Math.ceil(size / 4) > capsWords.length) {
      fail("the capability sets do not fit");
      return;
    }
    r._virgl_renderer_fill_caps(set, version, capsAt + 4 * next);
    capsWords[2 * (set - 1)] = version;
    capsWords[2 * (set - 1) + 1] = size;
    next += Math.ceil(size / 4);
  }
  Atomics.store(words, LINK.STATE, 1);
  post({ type: "ready" });

  const ringAt = word(LINK.RING_ADDR);
  const ringSize = word(LINK.RING_SIZE);
  const ring = new Uint32Array(memory.buffer, ringAt, ringSize / 4);
  /** each resource's backing (the iovec array the renderer keeps) */
  const backings = new Map<number, number>();
  let scanout: { id: number; x: number; y: number; width: number; height: number } | undefined;
  let present = false;
  let presentedAt = -Infinity;
  // the timings (virgl-stats): sums in ms and counts over the last period
  const stats = {
    since: performance.now(),
    turns: 0,
    waitMs: 0,
    submits: 0,
    submitMs: 0,
    records: 0,
    fences: 0,
    fenceMs: 0,
    fenceMaxMs: 0,
    presents: 0,
    presentMs: 0,
    outSum: 0,
    outMax: 0,
  };
  /** the fences out, in the order made: their ids and when they were made. The renderer's fences are mergeable: when
   *  several pass together it reports the last only, which stands for every fence made before it. */
  const fenceMade: { id: number; at: number }[] = [];

  const dropBacking = (id: number) => {
    const iov = backings.get(id);
    if (iov === undefined) return;
    r._virgl_renderer_resource_detach_iov(id, 0, 0);
    r._free(iov);
    backings.delete(id);
  };

  /** Run the record at byte `at` of the ring. */
  const run = (at: number) => {
    const w = (k: number) => ring[(at + RECORD) / 4 + k];
    const wordsAt = ringAt + at + RECORD;
    switch (ring[at / 4 + 1]) {
      case OP.CTX_CREATE:
        r._virgl_renderer_context_create(w(0), w(1), wordsAt + 8);
        break;
      case OP.CTX_DESTROY:
        r._virgl_renderer_context_destroy(w(0));
        break;
      case OP.CTX_ATTACH:
        r._virgl_renderer_ctx_attach_resource(w(0), w(1));
        break;
      case OP.CTX_DETACH:
        r._virgl_renderer_ctx_detach_resource(w(0), w(1));
        break;
      case OP.RESOURCE_CREATE:
        // (the record's words are the renderer's virgl_renderer_resource_create_args, in its order)
        r._virgl_renderer_resource_create(wordsAt, 0, 0);
        break;
      case OP.RESOURCE_UNREF:
        dropBacking(w(0));
        r._virgl_renderer_resource_unref(w(0));
        if (scanout?.id === w(0)) scanout = undefined;
        break;
      case OP.ATTACH_BACKING: {
        // (the entries, module addresses and lengths, are the renderer's struct iovec on wasm32: copied, as the
        // renderer keeps them)
        const id = w(0);
        const count = w(1);
        dropBacking(id);
        const iov = r._malloc(Math.max(8, 8 * count));
        new Uint32Array(memory.buffer, iov, 2 * count).set(
          ring.subarray((at + RECORD) / 4 + 2, (at + RECORD) / 4 + 2 + 2 * count),
        );
        if (r._virgl_renderer_resource_attach_iov(id, iov, count) === 0) backings.set(id, iov);
        else r._free(iov);
        break;
      }
      case OP.DETACH_BACKING:
        dropBacking(w(0));
        break;
      case OP.TRANSFER_TO_HOST:
      case OP.TRANSFER_FROM_HOST: {
        const offset = BigInt(w(11)) | (BigInt(w(12)) << 32n);
        if (ring[at / 4 + 1] === OP.TRANSFER_TO_HOST)
          r._virgl_renderer_transfer_write_iov(w(0), w(1), w(2), w(3), w(4), wordsAt + 20, offset, 0, 0);
        else r._virgl_renderer_transfer_read_iov(w(0), w(1), w(2), w(3), w(4), wordsAt + 20, offset, 0, 0);
        break;
      }
      case OP.SUBMIT: {
        const t = performance.now();
        r._virgl_renderer_submit_cmd(wordsAt + 8, w(0), w(1) / 4);
        stats.submits++;
        stats.submitMs += performance.now() - t;
        break;
      }
      case OP.SCANOUT:
        scanout = w(0) === 0 ? undefined : { id: w(0), x: w(1), y: w(2), width: w(3), height: w(4) };
        present = scanout !== undefined;
        break;
      case OP.FLUSH:
        if (scanout?.id === w(0)) present = true;
        break;
      case OP.CURSOR: {
        // the cursor's picture read back (64 x 64, B, G, R, A as the guest drew it)
        const data = r._virgl_renderer_get_cursor_data(w(0), scratch, scratch + 4);
        if (data !== 0) {
          const [width, height] = new Uint32Array(memory.buffer, scratch, 2);
          const out = new Uint32Array(memory.buffer, word(LINK.CURSOR_ADDR), 64 * 64);
          const src = new Uint32Array(memory.buffer, data, width * height);
          out.fill(0);
          for (let y = 0; y < Math.min(64, height); y++) {
            out.set(src.subarray(y * width, y * width + Math.min(64, width)), y * 64);
          }
          r._free(data);
          Atomics.add(words, LINK.CURSOR_SHAPE, 1);
        }
        break;
      }
      case OP.RESET:
        for (const id of backings.keys()) dropBacking(id);
        r._virgl_renderer_reset();
        scanout = undefined;
        break;
    }
    // a fenced command: its fence follows it (fences pass in order)
    if (ring[at / 4 + 2] !== 0) {
      r._virgl_renderer_create_fence(ring[at / 4 + 3], ring[at / 4 + 4]);
      fenceMade.push({ id: ring[at / 4 + 3], at: performance.now() });
    }
    stats.records++;
  };

  const fences = r._malloc(4 * 256);
  for (;;) {
    const head = word(LINK.HEAD);
    let tail = word(LINK.TAIL);
    while (tail !== head) {
      const at = tail % ringSize;
      const len = ring[at / 4];
      if (ring[at / 4 + 1] !== OP.WRAP) {
        try {
          run(at);
        } catch (error) {
          log(`3D: a command failed: ${String(error)}`);
        }
      }
      tail = (tail + len) >>> 0;
      Atomics.store(words, LINK.TAIL, tail | 0);
    }
    // the fences that passed (the renderer looks at its GL fences)
    r._virgl_renderer_poll();
    const n = r._tm_virgl_take_fences(fences, 256);
    if (n > 0) {
      const passed = new Uint32Array(memory.buffer, fences, n);
      Atomics.store(words, LINK.FENCE_DONE, passed[n - 1] | 0);
      const now = performance.now();
      for (const id of passed) {
        const k = fenceMade.findIndex((f) => f.id === id);
        for (const f of fenceMade.splice(0, k + 1)) {
          stats.fences++;
          stats.fenceMs += now - f.at;
          stats.fenceMaxMs = Math.max(stats.fenceMaxMs, now - f.at);
        }
      }
    }
    if (present && scanout !== undefined && performance.now() - presentedAt >= PRESENT_MS) {
      present = false;
      presentedAt = performance.now();
      if (canvas.width !== scanout.width || canvas.height !== scanout.height) {
        canvas.width = scanout.width;
        canvas.height = scanout.height;
      }
      const t = performance.now();
      if (r._tm_virgl_present(scanout.id, scanout.x, scanout.y, scanout.width, scanout.height) === 0) {
        const picture = canvas.transferToImageBitmap();
        post({ type: "frame", picture }, [picture]);
      }
      stats.presents++;
      stats.presentMs += performance.now() - t;
    }
    stats.turns++;
    stats.outSum += fenceMade.length;
    stats.outMax = Math.max(stats.outMax, fenceMade.length);
    if (start.stats && performance.now() - stats.since >= 2000) {
      const s = stats;
      const avg = (sum: number, n: number) => (n === 0 ? "-" : (sum / n).toFixed(2));
      r._tm_virgl_switch_stats(scratch);
      const [switches, switchUs, saveUs] = new Uint32Array(memory.buffer, scratch, 3);
      log(
        `3D stats (2 s): ${s.turns} turns, waited ${avg(s.waitMs, s.turns)} ms a turn; ${s.records} records, ` +
          `${s.submits} submits ${avg(s.submitMs, s.submits)} ms each; ${s.fences} fences passed ` +
          `${avg(s.fenceMs, s.fences)} ms after made (max ${s.fenceMaxMs.toFixed(1)}), ${avg(s.outSum, s.turns)} out ` +
          `(max ${s.outMax}); ${s.presents} presents ` +
          `${avg(s.presentMs, s.presents)} ms each; ${switches} context switches ` +
          `${avg(switchUs / 1000, switches)} ms each (saving ${avg(saveUs / 1000, switches)})`,
      );
      Object.assign(stats, {
        since: performance.now(),
        turns: 0,
        waitMs: 0,
        submits: 0,
        submitMs: 0,
        records: 0,
        fences: 0,
        fenceMs: 0,
        fenceMaxMs: 0,
        presents: 0,
        presentMs: 0,
        outSum: 0,
        outMax: 0,
      });
    }
    // wait for the device's doorbell (WebGL's fences pass only between tasks: while some are out, look again soon)
    const bell = Atomics.load(words, LINK.DOORBELL);
    const waitFrom = performance.now();
    if (word(LINK.HEAD) === word(LINK.TAIL)) {
      // (fences out are looked at again in a millisecond, or sooner if the device rings; a picture waiting to be
      // sent is sent when its time comes)
      const timeout =
        fenceMade.length > 0 ? 1 : present ? Math.max(1, PRESENT_MS - (performance.now() - presentedAt)) : 100;
      if (waitAsync !== undefined) {
        const wait = waitAsync(words, LINK.DOORBELL, bell, timeout);
        // (the bell rang meanwhile: still a turn of the event loop, where WebGL's fences change)
        await (wait.async ? wait.value : new Promise((resolve) => setTimeout(resolve, 0)));
      } else {
        // (a browser without Atomics.waitAsync: a look every few milliseconds)
        await new Promise((resolve) => setTimeout(resolve, fenceMade.length > 0 ? 1 : 4));
      }
    } else {
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
    stats.waitMs += performance.now() - waitFrom;
  }
};
