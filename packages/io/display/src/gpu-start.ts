// Starting a 3D GPU's renderers (a VirGL GPU, with the guest's Vulkan if it is offered), for the PC and light machines.

import type { FileAt } from "@tidemarksh/machine";
import type { GpuMessage, GpuStart } from "./gpu.ts";

/** Whether the guest's Vulkan is offered: a VirGL GPU, when the machine tab asked for it (its `vulkan` parameter) and
 *  the browser has WebGPU. */
export async function vulkanOffered(virgl: boolean, log: (text: string) => void): Promise<boolean> {
  if (!virgl || !new URLSearchParams(location.search).has("vulkan")) return false;
  const gpu = (navigator as Navigator & { gpu?: { requestAdapter(): Promise<unknown> } }).gpu;
  if ((await gpu?.requestAdapter().catch(() => null)) == null) {
    log("3D: the browser has no WebGPU: the guest's Vulkan is not offered");
    return false;
  }
  return true;
}

/** Where a GPU's renderers run: the module's memory that holds the device's links (they run in rooms of it), the
 *  guest's memory, the links (the Vulkan renderer's 0: not offered), and the renderers' modules. */
export interface GpuParts {
  memory: WebAssembly.Memory;
  guest: WebAssembly.Memory;
  link: number;
  vulkan: number;
  virgl: string;
  venus: string;
  /** where a Suspend writes the OpenGL renderer's contents, and where a restore reads them from */
  save: FileAt | null;
  load: FileAt | null;
}

/** A 3D GPU's renderers: their own worker (its debug flags from the machine tab's parameters). `show`: the
 *  scanout's pictures. */
export function startGpu(p: GpuParts, log: (text: string) => void, show: (picture: ImageBitmap) => void): Worker {
  const worker = new Worker(new URL("./gpu-worker.ts", import.meta.url), { type: "module" });
  const params = new URLSearchParams(location.search);
  worker.onmessage = (event: MessageEvent<GpuMessage>) => {
    const message = event.data;
    if (message.type === "log") log(message.text);
    else if (message.type === "ready") log("3D: the renderer runs on WebGL2");
    else if (message.type === "frame") show(message.picture);
  };
  worker.onerror = (event) => log(`3D: the renderer stopped: ${event.message}`);
  worker.postMessage({
    memory: p.memory,
    guest: p.guest,
    link: p.link,
    renderer: new URL(p.virgl, location.href).href,
    debug: params.get("virgl-debug"),
    check: params.has("virgl-check"),
    stats: params.has("virgl-stats"),
    venus: p.vulkan === 0 ? null : { renderer: new URL(p.venus, location.href).href, link: p.vulkan },
    venusDebug: params.has("venus-debug"),
    save: p.save,
    load: p.load,
  } satisfies GpuStart);
  return worker;
}
