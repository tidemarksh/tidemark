// The portal, the machine's tab's side: a guest's web server opened in a tab of its own, on an origin of its own
// (a name of the portal's site, which the page's own site serves: docs/hosting/site.md), as any site. The portal's site (packages/portal) is a page and a Service Worker; what
// the guest's pages ask for comes here, over a MessagePort, and goes to the guest's port over TCP (HTTP/1.1, the
// answer passed on as it comes; WebSocket). The portal's page reaches this tab through an iframe of this tab's origin
// (the bridge page, which calls `portalBridge`) and the broker, a SharedWorker of this origin.

import { type StreamRequest, requestStream } from "./http.ts";
import type { Machine } from "./types.ts";
import { connectWebSocket } from "./websocket.ts";

/** Where the portal's site answers for a portal of `name` (for example `https://${name}-portal.example.org/`): a site
 *  the page's own site serves, which lets this page's origin open portals. */
export type PortalSite = (name: string) => string;

export interface PortalOptions {
  /** where the portal's site answers for a name */
  site: PortalSite;
  /** the portal's name, its origin's first label (by default a new one, ending in the port) */
  name?: string;
  /** the bridge page of this origin, which calls `portalBridge` (by default /portal-bridge.html) */
  bridge?: string;
}

export interface Portal {
  readonly name: string;
  /** the portal's address: open it in a tab */
  readonly url: string;
  /** the portal stops: its tab gets nothing more */
  close(): void;
}

// The messages on a connection from a portal (its page's or its Service Worker's), and their answers.
/** A request: its answer comes on the port given with it (`head`, then `chunk`s, then `end`; or `error`). */
interface FetchMessage {
  type: "fetch";
  request: StreamRequest;
}
/** A WebSocket: it talks on the port given with it (`open`, `message`, `close`, `error`; `send`, `close`). */
interface WebSocketMessage {
  type: "ws";
  path: string;
  protocols: string[];
}

function broker(): SharedWorker {
  return new SharedWorker(new URL("./portal-broker.ts", import.meta.url), { type: "module", name: "tidemark-portal" });
}

/** A new name for a portal of the guest's `port`: random, so that every portal is an origin of its own. */
function newName(port: number): string {
  const bytes = crypto.getRandomValues(new Uint8Array(6));
  return `${Array.from(bytes, (b) => b.toString(36).padStart(2, "0")).join("")}-${port}`;
}

/** An absolute Location to the guest's own server, as a path of the portal. */
function local(location: string, port: number): string {
  try {
    const u = new URL(location);
    const ours = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"].includes(u.hostname);
    return ours && (u.port === "" ? 80 : Number(u.port)) === port ? u.pathname + u.search + u.hash : location;
  } catch {
    return location;
  }
}

/** Serve one connection from the portal: what comes on it goes to the guest's `port`. */
function serve(machine: Machine, port: number, channel: MessagePort): void {
  channel.onmessage = (event: MessageEvent<FetchMessage | WebSocketMessage>) => {
    const reply = event.ports[0];
    const m = event.data;
    if (m.type === "fetch") void pass(machine, port, m.request, reply);
    else if (m.type === "ws") void socket(machine, port, m, reply);
  };
}

async function pass(machine: Machine, port: number, request: StreamRequest, reply: MessagePort): Promise<void> {
  try {
    const answer = await requestStream(await machine.port(port).connect(), port, request);
    const headers = answer.headers.map(([k, v]): [string, string] =>
      k.toLowerCase() === "location" ? [k, local(v, port)] : [k, v],
    );
    reply.postMessage({ type: "head", status: answer.status, statusText: answer.statusText, headers });
    if (answer.body !== null) {
      const reader = answer.body.getReader();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        reply.postMessage({ type: "chunk", data: value }, [value.buffer]);
      }
    }
    reply.postMessage({ type: "end" });
  } catch (error) {
    reply.postMessage({ type: "error", message: error instanceof Error ? error.message : String(error) });
  }
}

async function socket(machine: Machine, port: number, m: WebSocketMessage, talk: MessagePort): Promise<void> {
  try {
    const ws = await connectWebSocket(await machine.port(port).connect(), m.path, `localhost:${port}`, m.protocols);
    talk.postMessage({ type: "open", protocol: ws.protocol });
    ws.onMessage((data, text) => talk.postMessage({ type: "message", data, text }, [data.buffer]));
    ws.onClose((code, reason) => talk.postMessage({ type: "close", code, reason }));
    talk.onmessage = (
      e: MessageEvent<{ type: "send"; data: string | Uint8Array } | { type: "close"; code?: number }>,
    ) => {
      if (e.data.type === "send") ws.send(e.data.data);
      else ws.close(e.data.code);
    };
  } catch (error) {
    talk.postMessage({ type: "error", message: error instanceof Error ? error.message : String(error) });
  }
}

/**
 * Open the guest's `port` (its web server) in a portal: returns its address, which the page opens in a tab of its own
 * (`window.open(portal.url)`). It lasts while this tab and the machine do.
 */
export function openPortal(machine: Machine, port: number, options: PortalOptions): Portal {
  const name = options.name ?? newName(port);
  const site = options.site;
  const bridge = new URL(options.bridge ?? "/portal-bridge.html", location.href).href;
  const shared = broker();
  shared.port.start();
  const requests = new MessageChannel();
  requests.port1.onmessage = (event) => {
    if ((event.data as { serve?: boolean }).serve) serve(machine, port, event.ports[0]);
  };
  shared.port.postMessage({ host: name }, [requests.port2]);
  const url = new URL(site(name));
  url.searchParams.set("tidemark-bridge", bridge);
  return {
    name,
    url: url.href,
    close: () => {
      shared.port.postMessage({ gone: name });
      requests.port1.close();
    },
  };
}

/**
 * The bridge page's work (an iframe of the machine's page's origin in the portal's page): it hands the portal's page
 * a connection to the machine's tab, for the portal named in its address (`?name=`) and only to that portal's origin.
 */
export function portalBridge(options: { site: PortalSite }): void {
  const name = new URLSearchParams(location.search).get("name") ?? "";
  const origin = new URL(options.site(name)).origin;
  const shared = broker();
  const waiting: ((port: MessagePort | null) => void)[] = [];
  shared.port.onmessage = (message: MessageEvent<{ port?: boolean }>) =>
    waiting.shift()?.(message.data.port ? message.ports[0] : null);
  shared.port.start();
  addEventListener("message", (event: MessageEvent<{ want?: number }>) => {
    if (event.origin !== origin || event.data.want === undefined) return;
    const id = event.data.want;
    waiting.push((port) => {
      if (port === null) parent.postMessage({ answer: id, none: true }, origin);
      else parent.postMessage({ answer: id }, origin, [port]);
    });
    shared.port.postMessage({ want: name });
  });
  parent.postMessage({ ready: true }, origin);
}
