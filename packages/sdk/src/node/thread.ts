// A light machine's thread in Node.js: the relay inside the process stands in for the WebSocket (the network thread
// opens `inprocess:`), then the thread's own script runs.

import { workerData } from "node:worker_threads";

import { InProcessRelay } from "./wisp.ts";

const Real = globalThis.WebSocket;
const WebSocketOrRelay = function (url: string, protocols?: string | string[]) {
  return url.startsWith("inprocess:") ? new InProcessRelay(url, protocols) : new Real(url, protocols);
} as unknown as typeof WebSocket;
Object.assign(WebSocketOrRelay, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });
globalThis.WebSocket = WebSocketOrRelay;

const { script } = workerData as { script: string };
// (the thread's script as this file is: TypeScript in the repository, JavaScript in the package)
const ext = import.meta.url.endsWith(".ts") ? "ts" : "js";
await import(new URL(`../../../user/src/${script}.${ext}`, import.meta.url).href);
