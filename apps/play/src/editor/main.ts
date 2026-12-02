// The editor: Code OSS's workbench in this frame (editor.html, in the demos' page), its server (the remote extension
// host: files, terminals, extensions, language servers) in the demos' machine, which the page has. The workbench
// reaches its server through the page (host.ts; frame.ts is what both agree on): a WebSocket over a TCP connection to
// the guest's port, with no server in between. A frame of its own, so that its keys, styles and globals stay its own.
// It opens on the tutorial's folder: its README in front, a terminal tab with a coding agent beside it; a link to the
// guest's own server (http://localhost:PORT) opens in a portal.

import { WEBVIEWS } from "../site.ts";
import { type EditorHost, HOST_NAME, type HostSocket } from "./frame.ts";
import { RESOURCE_PATH, type ResourceAnswer } from "./resources.ts";

const PORT = 8000;
const AUTHORITY = `tidemark:${PORT}`;
/** the folder the editor opens: the tutorial (image/tutorial) */
const FOLDER = "/home/dev/tutorial";
const step = document.querySelector<HTMLElement>("#step")!;
const say = (text: string) => {
  step.textContent = text;
  console.info(`[editor] ${(performance.now() / 1000).toFixed(1)} s: ${text}`);
};

const host = (parent as unknown as Record<string, EditorHost | undefined>)[HOST_NAME];
if (host === undefined) {
  say("The editor opens in the demos' page.");
  throw new Error("no page with the machine");
}

// (the Service Worker that passes the workbench's fetches of the guest's files to this frame: registered while the
// server starts, controlling this frame before the workbench is made)
const controlled = (async () => {
  const script = import.meta.env.DEV ? "/src/editor/resources-sw.ts" : "/editor-resources-sw.js";
  await navigator.serviceWorker.register(script, { type: "module", scope: "/editor" });
  if (navigator.serviceWorker.controller === null) {
    await new Promise((resolve) =>
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true }),
    );
  }
})();

say("starting the editor's server in the machine");
await host.ready;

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

/** A link to the guest's own server (http://localhost:PORT/...) as the same path in its port's portal. */
function resolveExternalUri(uri: { scheme: string; toString(skipEncoding?: boolean): string }) {
  if (uri.scheme !== "http") return uri;
  const link = new URL(uri.toString(true));
  if (!["localhost", "127.0.0.1", "0.0.0.0"].includes(link.hostname)) return uri;
  const at = new URL(host!.portal(Number(link.port || 80)));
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

/** The workbench's sockets: each a WebSocket to the server, which the page opens over a TCP connection to the guest. */
const webSocketFactory = {
  create(url: string) {
    const data = new Emitter();
    const open = new Emitter();
    const close = new Emitter();
    const error = new Emitter();
    let ws: HostSocket | undefined;
    let ended = false;
    const parsed = new URL(url);
    void (async () => {
      try {
        ws = await host!.socket(PORT, parsed.pathname + parsed.search, AUTHORITY);
        if (ended) return ws.close();
        // (the page's bytes copied into this frame's own array)
        ws.onMessage((m) => data.fire(new Uint8Array(m).buffer));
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

say("the editor runs");
document.querySelector("#starting")!.remove();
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
    // (light or dark as the computer is set, as the page)
    "window.autoDetectColorScheme": true,
    "workbench.preferredLightColorTheme": "Default Light Modern",
    "workbench.preferredDarkColorTheme": "Default Dark Modern",
    // (what it opens with is opened below)
    "workbench.startupEditor": "none",
    // (the README's preview in this page's extension host: the machine's is busy starting the languages' servers then)
    "remote.extensionKind": { "vscode.markdown-language-features": ["ui"] },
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
