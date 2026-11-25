/// <reference lib="webworker" />
// A VirGL GPU's renderer worker: the guest OpenGL renderer's module (crates/gpu/virgl, built by `cargo xtask wasm` into
// packages/webui/public/gpu/virgl/) on this worker's canvas and on the VM's own memory. The module runs what the
// device (crates/devices/src/virtio/gpu/virgl.rs) puts into their ring; this worker only drives it, as only a worker
// can: it waits for the device's doorbell, gives the module its turns, and sends each picture it draws to the page.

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

/** Where the link's state is and what "failed" is (tm_gpu_link's `word::STATE` and `FAILED`): the one word this
 *  worker writes, when the module cannot be loaded at all (the module tells the device itself otherwise). */
const LINK_STATE = 5;
const LINK_FAILED = 2;

/** The module's functions this worker calls (its exports, an underscore before each name). */
interface Renderer {
  _tm_gpu_virgl_init(link: number, debug: number, stats: number): number;
  _tm_gpu_virgl_turn(now: number): number;
  _tm_gpu_virgl_present(): number;
  _tm_gpu_virgl_wait_ms(now: number): number;
  _tm_gpu_virgl_doorbell(): number;
}

scope.onmessage = async (event: MessageEvent<GpuStart>) => {
  const start = event.data;
  const memory = start.memory;
  const log = (text: string) => {
    post({ type: "log", text });
    // (with the debug flags, the whole of it also on the console: the machine's log keeps the last lines only)
    if (start.debug !== null) console.log(text);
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
  } catch (error) {
    // (the device waits for the renderer: it is told it will not come)
    log(`3D: the renderer could not be loaded (build it with \`cargo xtask wasm\`): ${String(error)}`);
    Atomics.store(new Int32Array(memory.buffer, start.link, LINK_STATE + 1), LINK_STATE, LINK_FAILED);
    return;
  }
  // (the module says why in the log, and tells the device)
  if (r._tm_gpu_virgl_init(start.link, start.debug !== null ? 1 : 0, start.stats ? 1 : 0) !== 0) return;
  post({ type: "ready" });
  const doorbell = new Int32Array(memory.buffer, r._tm_gpu_virgl_doorbell(), 1);
  for (;;) {
    const due = r._tm_gpu_virgl_turn(performance.now());
    if (due !== 0) {
      const width = due >>> 16;
      const height = due & 0xffff;
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      if (r._tm_gpu_virgl_present() === 0) {
        const picture = canvas.transferToImageBitmap();
        post({ type: "frame", picture }, [picture]);
      }
    }
    // wait for the device's doorbell, as long as the module says (the bell is read first: a ring after it ends the wait)
    const bell = Atomics.load(doorbell, 0);
    const ms = r._tm_gpu_virgl_wait_ms(performance.now());
    if (ms === 0) {
      await new Promise((resolve) => setTimeout(resolve, 0));
    } else if (waitAsync !== undefined) {
      const wait = waitAsync(doorbell, 0, bell, ms);
      // (the bell rang meanwhile: still a turn of the event loop, where WebGL's fences change)
      await (wait.async ? wait.value : new Promise((resolve) => setTimeout(resolve, 0)));
    } else {
      // (a browser without Atomics.waitAsync: a look every few milliseconds)
      await new Promise((resolve) => setTimeout(resolve, Math.min(ms, 4)));
    }
  }
};
