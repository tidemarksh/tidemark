// A thread written as a Web Worker (its `self`, `postMessage`, `onmessage`), in Node.js: worker_threads' parent port
// stands in for the page, then the thread's own script (`workerData.script`, a module URL) runs. The machines' threads
// and the disk tools' are written for the browser and run here as they are. The relay inside the process stands in
// for the WebSocket of a machine without a relay of its own (`inprocess:`).

import { parentPort, workerData } from "node:worker_threads";

import { InProcessRelay } from "./wisp.ts";

const port = parentPort!;
type Listener = (event: { data: unknown }) => void;
const listeners = new Set<Listener>();
let onmessage: Listener | null = null;
const scope = globalThis as unknown as Record<string, unknown>;
scope.self = globalThis;
scope.postMessage = (message: unknown, transfer?: Transferable[]) => port.postMessage(message, transfer as never);
Object.defineProperty(globalThis, "onmessage", {
  get: () => onmessage,
  set: (f: Listener | null) => {
    onmessage = f;
  },
  configurable: true,
});
scope.addEventListener = (type: string, f: Listener) => {
  if (type === "message") listeners.add(f);
};
scope.removeEventListener = (type: string, f: Listener) => {
  if (type === "message") listeners.delete(f);
};
scope.close = () => process.exit(0);
port.on("message", (data: unknown) => {
  const event = { data };
  onmessage?.(event);
  for (const f of listeners) f(event);
});

const Real = globalThis.WebSocket;
const WebSocketOrRelay = function (url: string, protocols?: string | string[]) {
  return url.startsWith("inprocess:") ? new InProcessRelay(url, protocols) : new Real(url, protocols);
} as unknown as typeof WebSocket;
Object.assign(WebSocketOrRelay, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });
globalThis.WebSocket = WebSocketOrRelay;

await import((workerData as { script: string }).script);
