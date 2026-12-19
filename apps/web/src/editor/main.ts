import { WEBVIEWS } from "../site.ts";
import { type EditorHost, HOST_NAME, type HostSocket } from "./frame.ts";
import { RESOURCE_PATH, type ResourceAnswer } from "./resources.ts";

const PORT = 8000;
const AUTHORITY = `tidemark:${PORT}`;
const params = new URLSearchParams(location.search);
const FOLDER = params.get("folder") ?? "/home/dev/tutorial";
const startingEl = document.querySelector<HTMLElement>("#starting")!;
const step = document.querySelector<HTMLElement>("#step")!;
const say = (text: string) => {
  step.textContent = text;
};

const showError = (msg: string) => {
  step.textContent = `Code OSS failed to start: ${msg}`;
  let btn = startingEl.querySelector<HTMLButtonElement>("button");
  if (!btn) {
    btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = "Retry";
    btn.style.cssText =
      "padding:6px 14px;border-radius:6px;border:1px solid rgba(128,128,128,0.4);background:#007aff;color:#fff;font:500 12px system-ui,sans-serif;cursor:pointer;";
    btn.addEventListener("click", () => location.reload());
    startingEl.appendChild(btn);
  }
};

const host = (parent as unknown as Record<string, EditorHost | undefined>)[HOST_NAME];
if (host === undefined) {
  say("Open Code OSS from the Tidemark desktop.");
  throw new Error("no parent editor host");
}

// Register the optional remote-resource Service Worker. On LAN self-signed HTTPS
// certs or restricted contexts, SW registration can fail with SecurityError; degrade
// gracefully so Code OSS still boots and connects over WebSocket.
const registerResourceSw = async (): Promise<boolean> => {
  if (!("serviceWorker" in navigator)) return false;
  try {
    const script = import.meta.env.DEV ? "/src/editor/resources-sw.ts" : "/editor-resources-sw.js";
    await navigator.serviceWorker.register(script, { type: "module", scope: "/editor" });
    if (navigator.serviceWorker.controller === null) {
      await Promise.race([
        new Promise<void>((resolve) =>
          navigator.serviceWorker.addEventListener("controllerchange", () => resolve(), { once: true }),
        ),
        new Promise<void>((resolve) => setTimeout(resolve, 2500)),
      ]);
    }
    return navigator.serviceWorker.controller !== null;
  } catch {
    return false;
  }
};

const controlled = registerResourceSw();

try {
  say("Starting Code OSS server in Linux…");
  await host.ready;

  say("Loading Code OSS workbench…");
  const base = `${location.origin}/code-oss/`;
  (globalThis as { _VSCODE_FILE_ROOT?: string })._VSCODE_FILE_ROOT = `${base}out/`;
  await import(/* @vite-ignore */ `${base}out/nls.messages.js`);
  const workbench = await import(/* @vite-ignore */ `${base}out/vs/workbench/workbench.web.main.internal.js`);
  const { create, URI, Emitter } = workbench;

  const swReady = await controlled;
  const resourceRequests = new Emitter();
  if (swReady) {
    navigator.serviceWorker.addEventListener("message", (event: MessageEvent<{ type?: string; url?: string }>) => {
      const reply = event.ports[0];
      if (event.data.type !== "tidemark-resource" || event.data.url === undefined || reply === undefined) return;
      resourceRequests.fire({
        uri: URI.parse(event.data.url),
        respondWith(status: number, body: Uint8Array, headers: Record<string, string>) {
          const bytes = body.slice();
          reply.postMessage({ status, body: bytes, headers } satisfies ResourceAnswer, [bytes.buffer]);
        },
      });
    });
  }

  const resolveExternalUri = (uri: { scheme: string; toString(skipEncoding?: boolean): string }) => {
    if (uri.scheme !== "http") return uri;
    const link = new URL(uri.toString(true));
    if (!["localhost", "127.0.0.1", "0.0.0.0"].includes(link.hostname)) return uri;
    const at = new URL(host.portal(Number(link.port || 80)));
    at.pathname = link.pathname;
    for (const [k, v] of link.searchParams) at.searchParams.append(k, v);
    at.hash = link.hash;
    return URI.parse(at.href);
  };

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
          ws = await host.socket(PORT, parsed.pathname + parsed.search, AUTHORITY);
          if (ended) return ws.close();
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

  startingEl.remove();
  create(document.body, {
    remoteAuthority: AUTHORITY,
    webSocketFactory,
    resolveExternalUri,
    webviewEndpoint: WEBVIEWS,
    ...(swReady
      ? { remoteResourceProvider: { path: RESOURCE_PATH, onDidReceiveRequest: resourceRequests.event } }
      : {}),
    workspaceProvider: {
      workspace: { folderUri: URI.from({ scheme: "vscode-remote", authority: AUTHORITY, path: FOLDER }) },
      trusted: true,
      open: async () => false,
    },
    configurationDefaults: {
      "window.autoDetectColorScheme": true,
      "workbench.preferredLightColorTheme": "Default Light Modern",
      "workbench.preferredDarkColorTheme": "Default Dark Modern",
      "workbench.startupEditor": "readme",
      "remote.extensionKind": { "vscode.markdown-language-features": ["ui"] },
      "chat.disableAIFeatures": true,
      "workbench.secondarySideBar.defaultVisibility": "hidden",
      "go.toolsManagement.checkForUpdates": "off",
      "go.toolsManagement.autoUpdate": false,
      "go.showWelcome": false,
    },
    productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark Code", applicationName: "tidemark" },
  });
} catch (err) {
  showError(err instanceof Error ? err.message : String(err));
}
