// What the GPU worker is started with and what it says (gpu-worker.ts).

import type { FileAt } from "@tidemarksh/machine";

/** What the page gives a 3D GPU's worker (gpu-worker.ts). */
export interface GpuStart {
  /** the VM's memory: the renderers run in rooms of it */
  memory: WebAssembly.Memory;
  /** the guest's memory: the bytes the renderers share with the guest are there */
  guest: WebAssembly.Memory;
  /** where the device's link words are (`tm_gpu_link`) */
  link: number;
  /** the renderer's module (its wasm is beside it) */
  renderer: string;
  /** virglrenderer's debug flags (`VREND_DEBUG`), and its whole log; the machine tab's `virgl-debug` parameter */
  debug: string | null;
  /** the recorded GL state compared with WebGL's at each context switch (a difference goes to the log); the machine
   *  tab's `virgl-check` parameter */
  check: boolean;
  /** the worker's timings in the log every two seconds; the machine tab's `virgl-stats` parameter */
  stats: boolean;
  /** the guest Vulkan renderer: its module, and where the device's link with it is in the VM's memory */
  venus: { renderer: string; link: number } | null;
  /** the Vulkan renderer's state in the log every two seconds; the machine tab's `venus-debug` parameter */
  venusDebug: boolean;
  /** where the OpenGL renderer's resources' contents are written at a Suspend (none: the machine cannot be saved),
   *  and where a restore reads them back from */
  save: FileAt | null;
  load: FileAt | null;
}

/** What the renderer worker tells the page. */
export type GpuMessage =
  | { type: "log"; text: string }
  /** the renderer runs: the capability sets are filled */
  | { type: "ready" }
  /** the scanout's picture, flushed by the guest */
  | { type: "frame"; picture: ImageBitmap };
