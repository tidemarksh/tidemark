// The guest OpenGL renderer in the GPU worker: its module (crates/io/gpu/virgl, built by `cargo xtask wasm` into
// target/modules/gpu/virgl/) on the screen's canvas and on the VM's own memory. The module runs what the device
// (crates/io/devices/src/virtio/gpu/context.rs) hands it through their link; this drives it, as only a worker can: it
// waits for the device's doorbell, gives the module its turns, and has the screen show what it draws.

import { type SyncAccessHandle, openFile } from "@tidemarksh/machine";

import type { Screen } from "./screen.ts";
import type { GpuStart } from "./gpu.ts";

type WaitAsync = (
  array: Int32Array,
  index: number,
  value: number,
  timeout: number,
) => { async: false; value: string } | { async: true; value: Promise<string> };
const waitAsync = (Atomics as unknown as { waitAsync?: WaitAsync }).waitAsync;

/** Where the link's state is and what "failed" is (tm_gpu_link's `word::STATE` and `FAILED`): written here only when
 *  the module cannot be loaded at all (the module tells the device itself otherwise). */
const LINK_STATE = 3;
const LINK_FAILED = 2;

/** The module's functions (its exports, an underscore before each name). */
interface Module {
  _tm_gpu_virgl_init(link: number, debug: number, check: number, stats: number): number;
  _tm_gpu_virgl_turn(now: number): number;
  _tm_gpu_virgl_present(): number;
  _tm_gpu_virgl_wait_ms(now: number): number;
  _tm_gpu_virgl_doorbell(): number;
  /** what the renderer wants of the save's file: 0 nothing, 1 opened for writing (emptied), 2 for reading, 3 closed */
  _tm_gpu_virgl_file_wanted(): number;
  /** done: 1 open, -1 it could not be, 0 closed */
  _tm_gpu_virgl_file_given(how: number): void;
  /** the save's file while it is open (read by the module's library.js), and where its writes go on */
  saveFile?: SyncAccessHandle | null;
  saveEnd?: number;
}

/** Do what the renderer wants of the save's file (it waits meanwhile). */
async function serveFile(m: Module, start: GpuStart, log: (text: string) => void): Promise<void> {
  const wanted = m._tm_gpu_virgl_file_wanted();
  if (wanted === 0) return;
  if (wanted === 3) {
    m.saveFile?.close();
    m.saveFile = null;
    m._tm_gpu_virgl_file_given(0);
    return;
  }
  try {
    const at = wanted === 1 ? start.save : (start.load ?? start.save);
    if (at === null) throw new Error("the machine has nowhere to save the renderer's contents");
    const file = await openFile(at, wanted === 1 ? { create: true } : { readOnly: true });
    if (wanted === 1) file.truncate(0);
    m.saveFile = file;
    m.saveEnd = 0;
    m._tm_gpu_virgl_file_given(1);
  } catch (error) {
    log(`3D: the save's file: ${error instanceof Error ? error.message : String(error)}`);
    m._tm_gpu_virgl_file_given(-1);
  }
}

/** Load the renderer and run it for as long as the worker lives. `ready`: it runs (the capability sets filled). */
export async function runVirgl(start: GpuStart, screen: Screen, log: (text: string) => void, ready: () => void) {
  const memory = start.memory;
  let m: Module;
  try {
    const url = new URL(start.renderer, location.origin).href;
    const factory = (await import(/* @vite-ignore */ url)).default as (options: object) => Promise<Module>;
    m = await factory({
      wasmMemory: memory,
      // the guest's memory: the guest's pages and the Vulkan pool are there (crates/io/gpu/rt/guest.js)
      guestMemory: start.guest,
      canvas: screen.canvas,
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
  const on = (flag: boolean) => (flag ? 1 : 0);
  if (m._tm_gpu_virgl_init(start.link, on(start.debug !== null), on(start.check), on(start.stats)) !== 0) return;
  ready();
  const doorbell = new Int32Array(memory.buffer, m._tm_gpu_virgl_doorbell(), 1);
  for (;;) {
    const due = m._tm_gpu_virgl_turn(performance.now());
    await serveFile(m, start, log);
    if (due !== 0) screen.show(due >>> 16, due & 0xffff, () => m._tm_gpu_virgl_present() === 0);
    // wait for the device's doorbell, as long as the module says (the bell is read first: a ring after it ends the wait)
    const bell = Atomics.load(doorbell, 0);
    const ms = m._tm_gpu_virgl_wait_ms(performance.now());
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
}
