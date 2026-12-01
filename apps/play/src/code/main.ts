// The editor: Code OSS's workbench in this page, its server (the remote extension host: files, terminals, extensions,
// language servers) in a light Debian machine. The workbench reaches its server through the SDK: a WebSocket over a
// TCP connection to the guest's port, with no server in between. The machine is prepared: its image (image/Dockerfile,
// `pnpm image`) booted until the server answered and suspended there (`tidemark prepare`, `pnpm prepare-code`); the page
// resumes it.
import { connectWebSocket, createMachine, prepared } from "@tidemarksh/sdk";

const PREPARED = `${location.origin}/prepared/code/`;
const PORT = 8000;
const AUTHORITY = `tidemark:${PORT}`;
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
  await prepared(params.get("prepared") ?? PREPARED, {
    net: { relay: params.get("relay") ?? "ws://127.0.0.1:8765/" },
    assets: `${location.origin}/vm/`,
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
const { create, URI, Emitter } = workbench;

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
  workspaceProvider: {
    workspace: { folderUri: URI.from({ scheme: "vscode-remote", authority: AUTHORITY, path: "/home/dev" }) },
    trusted: true,
    open: async () => false,
  },
  configurationDefaults: {
    "workbench.colorTheme": "Default Dark Modern",
    "workbench.startupEditor": "none",
    // (the workbench's chat asks for a GitHub account and takes the keyboard: the coding agents are in the terminal)
    "chat.disableAIFeatures": true,
    "workbench.secondarySideBar.defaultVisibility": "hidden",
  },
  productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark code", applicationName: "tidemark" },
});
