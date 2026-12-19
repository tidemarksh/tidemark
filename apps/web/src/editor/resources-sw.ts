import { RESOURCE_PATH, type ResourceAnswer } from "./resources.ts";

interface Client {
  readonly id: string;
  readonly type: string;
  postMessage(message: unknown, transfer: Transferable[]): void;
}
interface FetchEvent extends Event {
  readonly request: Request;
  readonly clientId: string;
  respondWith(answer: Promise<Response>): void;
}
interface Waitable extends Event {
  waitUntil(work: Promise<unknown>): void;
}
const scope = globalThis as unknown as {
  clients: {
    claim(): Promise<void>;
    get(id: string): Promise<Client | undefined>;
    matchAll(options: { type: "window" }): Promise<Client[]>;
  };
  skipWaiting(): Promise<void>;
  addEventListener(type: "install" | "activate", f: (e: Waitable) => void): void;
  addEventListener(type: "fetch", f: (e: FetchEvent) => void): void;
};

scope.addEventListener("install", () => void scope.skipWaiting());
scope.addEventListener("activate", (e) => e.waitUntil(scope.clients.claim()));

scope.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (url.origin !== location.origin || url.pathname !== RESOURCE_PATH) return;
  e.respondWith(ask(e.clientId, url.href));
});

async function ask(clientId: string, url: string): Promise<Response> {
  const asking = clientId === "" ? undefined : await scope.clients.get(clientId);
  const pages = asking?.type === "window" ? [asking] : await scope.clients.matchAll({ type: "window" });
  const answer = await new Promise<ResourceAnswer | null>((resolve) => {
    let left = pages.length;
    if (left === 0) resolve(null);
    for (const page of pages) {
      const channel = new MessageChannel();
      channel.port1.onmessage = (m: MessageEvent<ResourceAnswer | null>) => {
        left -= 1;
        if (m.data !== null) resolve(m.data);
        else if (left === 0) resolve(null);
      };
      page.postMessage({ type: "tidemark-resource", url }, [channel.port2]);
    }
  });
  if (answer === null) return new Response("no editor page to ask", { status: 503 });
  return new Response(answer.body, { status: answer.status, headers: answer.headers });
}
