// The portal's Service Worker: every request of the portal's pages (but the portal's own files, under /__tidemark/)
// goes to the machine's tab over the connection a page gave it, and the guest's answer comes back as it comes. An
// HTML page gets the portal's script first (`pageMain`). Cookies are this origin's own (the browser's store): sent
// with each request, and set from each answer. A Service Worker may be stopped by the browser at any time, and its
// connection with it: then it asks its pages for a new one.

import { portalName } from "./config.ts";
import { pageMain } from "./page.ts";

// (the Service Worker's global scope, typed as much as is used: the DOM's types are the pages')
interface Clients {
  claim(): Promise<void>;
  matchAll(options: { type: "window"; includeUncontrolled: boolean }): Promise<{ postMessage(m: unknown): void }[]>;
}
interface FetchEvent extends Event {
  request: Request;
  respondWith(answer: Promise<Response>): void;
}
interface Waitable extends Event {
  waitUntil(work: Promise<unknown>): void;
}
interface CookieStore {
  getAll(): Promise<{ name: string; value: string }[]>;
  set(cookie: { name: string; value: string; path?: string; expires?: number }): Promise<void>;
  delete(name: string): Promise<void>;
}
const scope = globalThis as unknown as {
  clients: Clients;
  skipWaiting(): Promise<void>;
  cookieStore?: CookieStore;
  addEventListener(type: "install" | "activate", f: (e: Waitable) => void): void;
  addEventListener(type: "fetch", f: (e: FetchEvent) => void): void;
  addEventListener(type: "message", f: (e: MessageEvent) => void): void;
};

const OWN = "/__tidemark/";
/** How long the guest's answer's head is waited for. */
const HEAD_WAIT_MS = 60_000;

let connection: MessagePort | null = null;
let waiting: ((port: MessagePort | null) => void)[] = [];

scope.addEventListener("install", () => void scope.skipWaiting());
scope.addEventListener("activate", (e) => e.waitUntil(scope.clients.claim()));
scope.addEventListener("message", (e: MessageEvent<{ type?: string }>) => {
  if (e.data?.type !== "port") return;
  connection = e.ports[0];
  for (const w of waiting.splice(0)) w(connection);
  (e.source as { postMessage(m: unknown): void } | null)?.postMessage({ type: "port-taken" });
});

/** The connection to the machine's tab: the one this worker has, or one a page gives it when asked. */
async function connectionNow(): Promise<MessagePort | null> {
  if (connection !== null) return connection;
  const pages = await scope.clients.matchAll({ type: "window", includeUncontrolled: true });
  for (const page of pages) page.postMessage({ type: "need-port" });
  return new Promise((resolve) => {
    waiting.push(resolve);
    setTimeout(() => {
      waiting = waiting.filter((w) => w !== resolve);
      resolve(null);
    }, 5_000);
  });
}

scope.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (url.origin !== location.origin || url.pathname.startsWith(OWN)) return;
  e.respondWith(pass(e.request, url));
});

async function pass(request: Request, url: URL): Promise<Response> {
  const port = await connectionNow();
  if (port === null) {
    // (a page loaded with no connection to give: the portal's page gets one, then loads this page again)
    if (request.mode === "navigate") return fetch(OWN);
    return new Response("The machine's tab is not reachable: open the portal again from it.", { status: 502 });
  }
  const body =
    request.method === "GET" || request.method === "HEAD" ? null : new Uint8Array(await request.arrayBuffer());
  const headers: [string, string][] = [];
  request.headers.forEach((value, name) => headers.push([name, value]));
  const cookies = (await scope.cookieStore?.getAll()) ?? [];
  if (cookies.length > 0) headers.push(["cookie", cookies.map((c) => `${c.name}=${c.value}`).join("; ")]);
  // (an answer the guest compresses could not be told apart from the bytes it is: none is asked for)
  headers.push(["accept-encoding", "identity"]);
  const reply = new MessageChannel();
  const path = url.pathname + url.search;
  port.postMessage({ type: "fetch", request: { method: request.method, path, headers, body } }, [
    reply.port2,
    ...(body !== null ? [body.buffer] : []),
  ]);
  return answer(reply.port1, request);
}

type Reply =
  | { type: "head"; status: number; statusText: string; headers: [string, string][] }
  | { type: "chunk"; data: Uint8Array }
  | { type: "end" }
  | { type: "error"; message: string };

function answer(reply: MessagePort, request: Request): Promise<Response> {
  return new Promise((resolve) => {
    let sink: ReadableStreamDefaultController<Uint8Array> | null = null;
    let headed = false;
    const body = new ReadableStream<Uint8Array>({
      start: (c) => {
        sink = c;
      },
      cancel: () => reply.close(),
    });
    const timer = setTimeout(() => {
      if (!headed) resolve(new Response("The guest's server did not answer.", { status: 504 }));
    }, HEAD_WAIT_MS);
    reply.onmessage = (e: MessageEvent<Reply>) => {
      const m = e.data;
      if (m.type === "head") {
        headed = true;
        clearTimeout(timer);
        const headers = new Headers();
        for (const [k, v] of m.headers) {
          if (k.toLowerCase() === "set-cookie") void setCookie(v);
          else headers.append(k, v);
        }
        const none = m.status === 204 || m.status === 205 || m.status === 304 || request.method === "HEAD";
        const status = m.status < 200 || m.status > 599 ? 502 : m.status;
        let stream: ReadableStream<Uint8Array> | null = none ? null : body;
        // (an answer compressed anyway is undone here: a page reads the answer's own bytes)
        const coding = headers.get("content-encoding")?.toLowerCase();
        if (stream !== null && (coding === "gzip" || coding === "deflate")) {
          stream = stream.pipeThrough(
            new DecompressionStream(coding) as unknown as ReadableWritablePair<Uint8Array, Uint8Array>,
          );
          headers.delete("content-encoding");
          headers.delete("content-length");
        }
        const page = request.destination === "document" || request.destination === "iframe";
        // Allow embedding portal origins inside same-site COEP pages (tidemark.sh built-in browser).
        if (!headers.has("cross-origin-resource-policy")) {
          headers.set("cross-origin-resource-policy", "same-site");
        }
        if (page && !headers.has("cross-origin-embedder-policy")) {
          headers.set("cross-origin-embedder-policy", "require-corp");
        }
        const response = new Response(stream, { status, statusText: m.statusText, headers });
        if (stream !== null && page && headers.get("content-type")?.includes("text/html")) {
          void withScript(response).then(resolve);
        } else resolve(response);
      } else if (m.type === "chunk") sink?.enqueue(m.data);
      else if (m.type === "end") {
        sink?.close();
        reply.close();
      } else {
        clearTimeout(timer);
        if (!headed) resolve(new Response(`The guest's server could not be reached: ${m.message}`, { status: 502 }));
        else sink?.error(new Error(m.message));
        reply.close();
      }
    };
  });
}

/** The page with the portal's script first in its head (before the page's own scripts). */
async function withScript(response: Response): Promise<Response> {
  const html = await response.text();
  const tag = `<script>(${pageMain.toString()})(${JSON.stringify(portalName(location.host))});</script>`;
  const head = /<head(\s[^>]*)?>/i.exec(html);
  const doctype = /^\s*<!doctype[^>]*>/i.exec(html);
  const at = head !== null ? head.index + head[0].length : doctype !== null ? doctype[0].length : 0;
  const headers = new Headers(response.headers);
  headers.delete("content-length");
  return new Response(html.slice(0, at) + tag + html.slice(at), {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

/** A Set-Cookie of the guest's, into this origin's cookies (its name, value, path, and when it expires). */
async function setCookie(line: string): Promise<void> {
  const store = scope.cookieStore;
  if (store === undefined) return;
  const [pair, ...attributes] = line.split(";").map((p) => p.trim());
  const eq = pair.indexOf("=");
  if (eq <= 0) return;
  const cookie: { name: string; value: string; path?: string; expires?: number } = {
    name: pair.slice(0, eq),
    value: pair.slice(eq + 1),
  };
  for (const a of attributes) {
    const [k, v = ""] = a.split("=");
    const key = k.toLowerCase();
    if (key === "path") cookie.path = v;
    else if (key === "max-age") cookie.expires = Date.now() + Number(v) * 1000;
    else if (key === "expires") cookie.expires = Date.parse(v);
  }
  if (cookie.expires !== undefined && cookie.expires <= Date.now()) await store.delete(cookie.name);
  else await store.set(cookie);
}
