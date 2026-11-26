// The guest Vulkan renderer in the GPU worker: its module (crates/gpu/venus, built by `cargo xtask wasm` into
// packages/webui/public/gpu/venus/) in its own memory (the page made it; the machine's device writes the link into it),
// on this worker's WebGPU device. The module runs what the device hands it; this drives it, as only a worker can: it
// waits for the device's doorbell, and gives the module its turns (soon again while the renderer's threads are busy).

import type { GpuStart } from "./shared.ts";

type WaitAsync = (
  array: Int32Array,
  index: number,
  value: number,
  timeout: number,
) => { async: false; value: string } | { async: true; value: Promise<string> };
const waitAsync = (Atomics as unknown as { waitAsync?: WaitAsync }).waitAsync;

/** Where the link's state is in the renderer's memory and what "failed" is (tm_gpu_link's `VENUS_LINK_BASE`,
 *  `word::STATE` and `FAILED`): written here only when the module cannot be loaded at all. */
const LINK_AT = 1 << 20;
const LINK_STATE_AT = LINK_AT + 3 * 4;
const LINK_FAILED = 2;

/** The module's functions (its exports, an underscore before each name). */
interface Module {
  _tm_gpu_venus_init(): number;
  _tm_gpu_venus_turn(): void;
  _tm_gpu_venus_wait_ms(): number;
  _tm_gpu_venus_doorbell(): number;
  _tm_gpu_venus_describe(out: number, len: number): number;
  _malloc(size: number): number;
}

/** Load the renderer and run it for as long as the worker lives. */
export async function runVenus(venus: NonNullable<GpuStart["venus"]>, log: (text: string) => void, debug: boolean) {
  const failed = (why: string) => {
    log(`3D: the Vulkan renderer could not start: ${why}`);
    // (the device waits for the renderer: it is told it will not come)
    Atomics.store(new Int32Array(venus.memory.buffer), LINK_STATE_AT / 4, LINK_FAILED);
  };
  let m: Module;
  try {
    const gpu = (navigator as Navigator & { gpu?: GPU }).gpu;
    const adapter = await gpu?.requestAdapter();
    if (!adapter) return failed("this worker has no WebGPU adapter");
    const device = await adapter.requestDevice();
    void device.lost.then((info) => log(`3D: the WebGPU device was lost: ${info.message}`));
    // (what WebGPU refuses: a sign of what the renderer gets wrong)
    device.addEventListener("uncapturederror", (event) => {
      log(`3D: WebGPU: ${(event as GPUUncapturedErrorEvent).error.message}`);
    });
    const url = new URL(venus.renderer, location.origin).href;
    const factory = (await import(/* @vite-ignore */ url)).default as (options: object) => Promise<Module>;
    m = await factory({
      wasmMemory: venus.memory,
      preinitializedWebGPUDevice: device,
      locateFile: (file: string) => new URL(file, url).href,
      print: (text: string) => log(text),
      printErr: (text: string) => log(text),
    });
  } catch (error) {
    return failed(`${String(error)} (build it with \`cargo xtask wasm\`)`);
  }
  // (the module says why in the log, and tells the device)
  if (m._tm_gpu_venus_init() !== 0) return;
  log("3D: the Vulkan renderer runs on WebGPU");
  const doorbell = new Int32Array(venus.memory.buffer, m._tm_gpu_venus_doorbell(), 1);
  try {
    await drive(m, doorbell, debug, venus.memory, log);
  } catch (error) {
    // (a trap in the module: what it was, and where)
    log(`3D: the Vulkan renderer stopped: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  }
}

/** Give the module its turns: when the device rings, or soon while its threads are busy. */
async function drive(
  m: Module,
  doorbell: Int32Array,
  debug: boolean,
  memory: WebAssembly.Memory,
  log: (text: string) => void,
) {
  // (with the machine tab's venus-debug: the renderer's fibers in the log every two seconds, when they change)
  const described = debug ? { at: 0, last: "", buffer: m._malloc(4096) } : undefined;
  for (;;) {
    m._tm_gpu_venus_turn();
    if (described !== undefined && performance.now() - described.at > 2000) {
      described.at = performance.now();
      const n = m._tm_gpu_venus_describe(described.buffer, 4096);
      // (and the guest's reads and writes of the host visible region so far: tm_gpu_link's WINDOW_READS, WINDOW_WRITES)
      const words = new Uint32Array(memory.buffer, LINK_AT, 9);
      const text =
        new TextDecoder().decode(new Uint8Array(memory.buffer, described.buffer, n).slice()) +
        `; window reads ${words[7]}, writes ${words[8]}`;
      if (text !== described.last) log(`3D: Vulkan renderer's fibers: ${text}`);
      described.last = text;
    }
    const bell = Atomics.load(doorbell, 0);
    const ms = m._tm_gpu_venus_wait_ms();
    if (waitAsync !== undefined) {
      const wait = waitAsync(doorbell, 0, bell, ms);
      // (the bell rang meanwhile: still a turn of the event loop, where WebGPU's work completes)
      await (wait.async ? wait.value : new Promise((resolve) => setTimeout(resolve, 0)));
    } else {
      await new Promise((resolve) => setTimeout(resolve, Math.min(ms, 4)));
    }
  }
}
