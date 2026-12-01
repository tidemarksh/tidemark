// The threads of a machine in Node.js: worker_threads, each shown to the code that starts it as a Web Worker (its
// `postMessage`, `onmessage`, `onerror`, `terminate`), running a script written as a Web Worker (`web-worker.ts`).

import { Worker } from "node:worker_threads";

/** A thread running the module at `script` (a URL), as a Web Worker. */
export function webWorker(script: URL): globalThis.Worker {
  // (the bootstrap as this file is: TypeScript in the repository, JavaScript in the package)
  const ext = import.meta.url.endsWith(".ts") ? "ts" : "js";
  const w = new Worker(new URL(`./web-worker.${ext}`, import.meta.url), { workerData: { script: script.href } });
  const t = {
    onmessage: null as ((event: { data: unknown }) => void) | null,
    onerror: null as ((event: { message: string }) => void) | null,
    postMessage: (message: unknown, transfer?: Transferable[]) => w.postMessage(message, transfer as never),
    terminate: () => void w.terminate(),
    addEventListener: (type: string, f: (event: { data: unknown }) => void) => {
      if (type === "message") w.on("message", (data) => f({ data }));
    },
  };
  w.on("message", (data) => t.onmessage?.({ data }));
  w.on("error", (error) => t.onerror?.({ message: error instanceof Error ? error.message : String(error) }));
  return t as unknown as globalThis.Worker;
}
