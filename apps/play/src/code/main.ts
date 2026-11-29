// The editor: Code OSS's workbench in this page, its server (the remote extension host: files, terminals, extensions,
// language servers) in a light Debian machine. The workbench reaches its server through the SDK: a WebSocket over a
// TCP connection to the guest's port, with no server in between. The image is set up so that booting it is all this
// page does: its server starts as the user dev (`pnpm image` makes it: image/Dockerfile).
import { createMachine, connectWebSocket } from "@tidemarksh/sdk";

const IMAGE = `${location.origin}/images/debian-13-code-x86_64.qcow2`;
const PORT = 8000;
const AUTHORITY = `tidemark:${PORT}`;
const params = new URLSearchParams(location.search);
const starting = document.querySelector<HTMLElement>("#starting")!;
const step = document.querySelector<HTMLElement>("#step")!;
const shown = document.querySelector<HTMLElement>("#console")!;
const say = (text: string) => (step.textContent = text);

say("making the machine (the first time, its image is fetched)");
const vm = await createMachine({
  name: "code",
  kind: params.get("kind") ?? "x86_64-light",
  cpus: Number(params.get("cpus") ?? 4),
  memoryMib: Number(params.get("mem") ?? 4096),
  disks: [{ image: params.get("image") ?? IMAGE, sizeGib: 16 }],
  relay: params.get("relay") ?? "ws://127.0.0.1:8765/",
  assets: `${location.origin}/vm/`,
});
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
    if ((await vm.port(PORT).fetch("/version")).status < 500) break;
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
  },
  productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark code", applicationName: "tidemark" },
});
