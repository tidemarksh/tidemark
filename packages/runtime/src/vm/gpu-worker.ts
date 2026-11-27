/// <reference lib="webworker" />
// A 3D GPU's worker: it starts the screen, the guest OpenGL renderer (virgl.ts) and, if the guest's Vulkan is offered,
// the Vulkan renderer (venus.ts), and tells the page what they say.

import { Screen } from "./screen.ts";
import type { GpuMessage, GpuStart } from "./shared.ts";
import { runVenus } from "./venus.ts";
import { runVirgl } from "./virgl.ts";

const scope = self as unknown as DedicatedWorkerGlobalScope;
const post = (message: GpuMessage, transfer: Transferable[] = []) => scope.postMessage(message, transfer);

scope.onmessage = async (event: MessageEvent<GpuStart>) => {
  const start = event.data;
  const log = (text: string) => {
    post({ type: "log", text });
    // (with the debug flags, the whole of it also on the console: the machine's log keeps the last lines only)
    if (start.debug !== null) console.log(text);
  };
  await Promise.all([
    runVirgl(start, new Screen(post), log, () => post({ type: "ready" })),
    start.venus === null ? undefined : runVenus(start.venus, start.memory, start.guest, log, start.venusDebug),
  ]);
};
