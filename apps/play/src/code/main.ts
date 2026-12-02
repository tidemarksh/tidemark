// The editor: Code OSS's workbench in this page, its server (the remote extension host: files, terminals, extensions,
// language servers) in a light Debian machine. The workbench reaches its server through the SDK: a WebSocket over a
// TCP connection to the guest's port, with no server in between. It opens on the tutorial's folder: its README in
// front, a terminal tab with a coding agent beside it; a link to the guest's own server (http://localhost:PORT) opens
// in a portal. The machine is prepared: its image (image/Dockerfile, `pnpm image`) booted until it was ready and
// suspended there (`tidemark prepare`, `pnpm prepare-demo`); the page resumes it.
import { type Portal, connectWebSocket, createMachine, openPortal, prepared } from "@tidemarksh/sdk";

import { portalSite } from "../portal-site.ts";
import { ASSETS, PREPARED, RELAY, WEBVIEWS } from "../site.ts";
import { RESOURCE_PATH, type ResourceAnswer } from "./resources.ts";

// (the Service Worker that passes the workbench's fetches of the guest's files to this page: registered while the
// machine starts, controlling this page before the workbench is made)
const controlled = (async () => {
  const script = import.meta.env.DEV ? "/src/code/resources-sw.ts" : "/code-resources-sw.js";
  await navigator.serviceWorker.register(script, { type: "module", scope: "/code" });
  if (navigator.serviceWorker.controller === null) {
    await new Promise((resolve) =>
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true }),
    );
  }
})();
const PORT = 8000;
const AUTHORITY = `tidemark:${PORT}`;
/** the folder the editor opens: the tutorial (image/tutorial) */
const FOLDER = "/home/dev/tutorial";
const params = new URLSearchParams(location.search);
const starting = document.querySelector<HTMLElement>("#starting")!;
const step = document.querySelector<HTMLElement>("#step")!;
const shown = document.querySelector<HTMLElement>("#console")!;
// (each step and when it began, in the console too)
const say = (text: string) => {
  step.textContent = text;
  console.info(`[code] ${(performance.now() / 1000).toFixed(1)} s: ${text}`);
};

say("making the machine ready");
const vm = await createMachine(
  await prepared(params.get("prepared") ?? `${PREPARED}demo/`, {
    net: { relay: params.get("relay") ?? RELAY },
    assets: ASSETS,
  }),
);
// (the machine's console while it starts: its last lines, without the terminal's control sequences)
let lines = "";
const decoder = new TextDecoder();
const CONTROL = new RegExp(`${String.fromCharCode(27)}\\[[0-9;?]*[A-Za-z]`, "g");
const offConsole = vm.on("console", (bytes) => {
  lines = (lines + decoder.decode(bytes).replace(CONTROL, "").replaceAll("\r", "")).slice(-4000);
  shown.textContent = lines.split("\n").slice(-24).join("\n");
});
say("starting the machine");
await vm.start();

say("starting the editor's server in the machine");
// (its port answers once the machine is up and the server listens)
for (;;) {
  try {
    // (a try that is not answered in 3 s is given up: the guest may not be reachable yet)
    if ((await vm.port(PORT).fetch("/version", { signal: AbortSignal.timeout(3000) })).status < 500) break;
  } catch {
    // not yet
  }
  await new Promise((resolve) => setTimeout(resolve, 1000));
}

say("starting the editor");
const base = `${location.origin}/code-oss/`;
(globalThis as { _VSCODE_FILE_ROOT?: string })._VSCODE_FILE_ROOT = `${base}out/`;
await import(/* @vite-ignore */ `${base}out/nls.messages.js`);
const workbench = await import(/* @vite-ignore */ `${base}out/vs/workbench/workbench.web.main.internal.js`);
const { create, URI, Emitter, commands } = workbench;

/** The workbench's fetches of the guest's files, asked by the Service Worker (resources-sw.ts): the workbench reads
 *  each from the guest over its connection and answers it. */
const resourceRequests = new Emitter();
navigator.serviceWorker.addEventListener("message", (event: MessageEvent<{ type?: string; url?: string }>) => {
  const reply = event.ports[0];
  if (event.data.type !== "tidemark-resource" || event.data.url === undefined || reply === undefined) return;
  resourceRequests.fire({
    uri: URI.parse(event.data.url),
    respondWith(status: number, body: Uint8Array, headers: Record<string, string>) {
      // (a copy: the workbench's bytes may be a view of a buffer it keeps)
      const bytes = body.slice();
      reply.postMessage({ status, body: bytes, headers } satisfies ResourceAnswer, [bytes.buffer]);
    },
  });
});
await controlled;

/** The guest's own servers the editor opens, each in a portal: one a port, kept (the same origin each time). */
const portals = new Map<number, Portal>();
/** A link to the guest's own server (http://localhost:PORT/...) as the same path in its port's portal. */
function resolveExternalUri(uri: { scheme: string; toString(skipEncoding?: boolean): string }) {
  if (uri.scheme !== "http") return uri;
  const link = new URL(uri.toString(true));
  if (!["localhost", "127.0.0.1", "0.0.0.0"].includes(link.hostname)) return uri;
  const port = Number(link.port || 80);
  let portal = portals.get(port);
  if (portal === undefined) {
    portal = openPortal(vm, port, portalSite === undefined ? {} : { site: portalSite });
    portals.set(port, portal);
    say(`the guest's port ${port} opens in a portal, ${portal.url}`);
  }
  const at = new URL(portal.url);
  at.pathname = link.pathname;
  for (const [k, v] of link.searchParams) at.searchParams.append(k, v);
  at.hash = link.hash;
  return URI.parse(at.href);
}

/** A workbench command, tried again until the workbench takes it (its parts come up after `create` returns). */
async function command(id: string, ...args: unknown[]): Promise<unknown> {
  for (let tries = 1; ; tries++) {
    try {
      return await commands.executeCommand(id, ...args);
    } catch (error) {
      if (tries === 120) throw error;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }
}

/** The workbench's sockets: each a WebSocket to the server over a TCP connection the SDK opens to the guest. */
const webSocketFactory = {
  create(url: string) {
    const data = new Emitter();
    const open = new Emitter();
    const close = new Emitter();
    const error = new Emitter();
    let ws: Awaited<ReturnType<typeof connectWebSocket>> | undefined;
    let ended = false;
    const parsed = new URL(url);
    void (async () => {
      try {
        ws = await connectWebSocket(await vm.port(PORT).connect(), parsed.pathname + parsed.search, AUTHORITY);
        if (ended) return ws.close();
        ws.onMessage((m) => data.fire(m.buffer.slice(m.byteOffset, m.byteOffset + m.byteLength)));
        ws.onClose((code, reason) => close.fire({ code, reason, wasClean: code === 1000, event: undefined }));
        open.fire();
      } catch (e) {
        error.fire(e);
        close.fire(undefined);
      }
    })();
    return {
      onData: data.event,
      onOpen: open.event,
      onClose: close.event,
      onError: error.event,
      send: (bytes: ArrayBuffer | ArrayBufferView) =>
        ws?.send(
          bytes instanceof ArrayBuffer
            ? new Uint8Array(bytes)
            : new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength),
        ),
      close: () => {
        ended = true;
        ws?.close();
      },
    };
  },
};

offConsole();
say("the editor runs");
starting.remove();
create(document.body, {
  remoteAuthority: AUTHORITY,
  webSocketFactory,
  resolveExternalUri,
  webviewEndpoint: WEBVIEWS,
  remoteResourceProvider: { path: RESOURCE_PATH, onDidReceiveRequest: resourceRequests.event },
  workspaceProvider: {
    workspace: { folderUri: URI.from({ scheme: "vscode-remote", authority: AUTHORITY, path: FOLDER }) },
    trusted: true,
    open: async () => false,
  },
  configurationDefaults: {
    // (light or dark as the computer is set, as this page)
    "window.autoDetectColorScheme": true,
    "workbench.preferredLightColorTheme": "Default Light Modern",
    "workbench.preferredDarkColorTheme": "Default Dark Modern",
    // (what it opens with is opened below)
    "workbench.startupEditor": "none",
    // (the workbench's chat asks for a GitHub account and takes the keyboard: the coding agents are in the terminal)
    "chat.disableAIFeatures": true,
    "workbench.secondarySideBar.defaultVisibility": "hidden",
    // (Go's tools are in the machine: nothing to fetch or update; no page of its own on the first start)
    "go.toolsManagement.checkForUpdates": "off",
    "go.toolsManagement.autoUpdate": false,
    "go.showWelcome": false,
  },
  productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark code", applicationName: "tidemark" },
});

// What it opens with: the tutorial's README, then a terminal tab with the coding agent (a shell after it ends), and the
// README in front again.
await command(
  "markdown.showPreview",
  URI.from({ scheme: "vscode-remote", authority: AUTHORITY, path: `${FOLDER}/README.md` }),
);
await command("workbench.action.createTerminalEditor", {
  // (in the active group: the README's)
  location: { viewColumn: -1 },
  config: { name: "Claude Code", executable: "/bin/bash", args: ["-lc", "claude; exec bash -l"] },
  cwd: FOLDER,
});
await command("workbench.action.openEditorAtIndex1");
