// The editor: Code OSS's workbench in this page, its server (the remote extension host: files, terminals, extensions,
// language servers) in a light Debian machine. The workbench reaches its server through the SDK: a WebSocket over a
// TCP connection to the guest's port, with no server in between. The page gives the guest the server (a tarball of
// Code OSS's `vscode-reh-linux-x64`, its native modules built on Debian 13; `?server=` names another) through the
// guest agent.
import { createMachine, connectWebSocket } from "@tidemarksh/sdk";

const DEBIAN = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2";
const USER = "dev";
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
  disks: [{ image: params.get("image") ?? DEBIAN, sizeGib: 16 }],
  cloudInit: { user: USER, password: USER },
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

say("waiting for the machine's agent");
for (;;) {
  try {
    await vm.exec("/bin/true");
    break;
  } catch {
    await new Promise((resolve) => setTimeout(resolve, 2000));
  }
}

// The server: fetched once into /opt/code-oss, started as the user (its port the editor's own).
say("starting the editor's server in the machine");
const installed = await vm.exec("/usr/bin/test", ["-x", "/opt/code-oss/bin/code-server-oss"]);
if (installed.code !== 0) {
  const server = params.get("server") ?? `${location.origin}/code-oss-server-linux-x64.tar.gz`;
  say("giving the machine the editor's server");
  const tarball = new Uint8Array(await (await fetch(server)).arrayBuffer());
  await vm.writeFile("/tmp/code-oss-server.tar.gz", tarball);
  const unpacked = await vm.exec("/bin/sh", [
    "-c",
    "mkdir -p /opt/code-oss && tar -xzf /tmp/code-oss-server.tar.gz -C /opt/code-oss && rm /tmp/code-oss-server.tar.gz",
  ]);
  if (unpacked.code !== 0) {
    throw new Error(`the server could not be unpacked: ${new TextDecoder().decode(unpacked.stderr)}`);
  }
}
await vm.exec("/bin/sh", [
  "-c",
  `pgrep -f code-server-oss > /dev/null || runuser -u ${USER} -- sh -c 'cd && nohup /opt/code-oss/bin/code-server-oss --host 0.0.0.0 --port ${PORT} --without-connection-token --accept-server-license-terms > /tmp/code-server.log 2>&1 &'`,
]);
// (its port answers once it listens)
for (let k = 0; k < 120; k++) {
  try {
    const r = await vm.port(PORT).fetch("/version");
    if (r.status < 500) break;
  } catch {
    // not listening yet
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
    workspace: { folderUri: URI.from({ scheme: "vscode-remote", authority: AUTHORITY, path: `/home/${USER}` }) },
    trusted: true,
    open: async () => false,
  },
  configurationDefaults: {
    "workbench.colorTheme": "Default Dark Modern",
    "workbench.startupEditor": "none",
  },
  productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark code", applicationName: "tidemark" },
});
