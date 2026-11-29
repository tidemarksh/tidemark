// The editor: Code OSS in this page on the files of a light Debian machine, with its shells. The machine is the SDK's;
// Code OSS asks for files and shells through two commands this page answers (the extension in
// public/tidemark-extension).
import { type GuestConnection, createMachine } from "@tidemarksh/sdk";

import shellServer from "./shell.py?raw";

const DEBIAN = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2";
const USER = "dev";
const HOME = `/home/${USER}`;
const params = new URLSearchParams(location.search);
const starting = document.querySelector<HTMLElement>("#starting")!;
const say = (text: string) => (starting.textContent = text);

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
say("starting the machine");
await vm.start();

// the guest agent answers once cloud-init installed it
say("waiting for the machine's agent");
for (;;) {
  try {
    await vm.exec("/bin/true");
    break;
  } catch {
    await new Promise((resolve) => setTimeout(resolve, 2000));
  }
}
await vm.writeFile("/usr/local/bin/tm-shell", shellServer);
await vm.exec("/bin/sh", ["-c", `chmod 755 /usr/local/bin/tm-shell; nohup tm-shell ${USER} > /dev/null 2>&1 &`]);

const decoder = new TextDecoder();
const toB64 = (bytes: Uint8Array) => {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
};
const fromB64 = (text: string) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
const run = async (program: string, ...args: string[]) => {
  const r = await vm.exec(program, args);
  return { ok: r.code === 0, out: decoder.decode(r.stdout) };
};
// (what the agent makes is root's: it becomes the owner of the directory it is in)
const own = (path: string) => run("/bin/sh", "-c", 'chown --reference="$(dirname "$0")" "$0"', path);

/** The files, for the extension's file system. */
async function fs(op: string, path: string, other?: string): Promise<unknown> {
  switch (op) {
    case "stat": {
      const r = await run("/usr/bin/stat", "-L", "-c", "%F|%s|%Y", path);
      if (!r.ok) return null;
      const [kind, size, mtime] = r.out.trim().split("|");
      const type = kind === "directory" ? "directory" : kind.includes("file") ? "file" : "other";
      return { type, size: Number(size), mtime: Number(mtime) * 1000 };
    }
    case "list": {
      const r = await run("/usr/bin/find", path, "-mindepth", "1", "-maxdepth", "1", "-printf", "%y\t%f\n");
      if (!r.ok) return null;
      const kinds: Record<string, string> = { f: "file", d: "directory", l: "link" };
      return r.out
        .split("\n")
        .filter((line) => line !== "")
        .map((line) => [line.slice(2), kinds[line[0]] ?? "other"]);
    }
    case "read":
      try {
        return toB64(await vm.readFile(path));
      } catch {
        return null;
      }
    case "write":
      await vm.writeFile(path, fromB64(other!));
      await own(path);
      return null;
    case "mkdir":
      await run("/bin/mkdir", "-p", path);
      await own(path);
      return null;
    case "delete":
      await run("/bin/rm", "-rf", path);
      return null;
    case "rename":
      await run("/bin/mv", path, other!);
      return null;
  }
  throw new Error(`no file operation ${op}`);
}

/** The shells: a connection each to the guest's shell server, what it sends kept until the extension reads it. */
const shells = new Map<number, { conn: GuestConnection; pieces: (Uint8Array | null)[]; wake: (() => void) | null }>();
let nextShell = 1;
async function shell(op: string, id: number, a?: unknown, b?: unknown): Promise<unknown> {
  if (op === "open") {
    const conn = await vm.port(7000).connect();
    const s = { conn, pieces: [] as (Uint8Array | null)[], wake: null as (() => void) | null };
    conn.onData((piece) => {
      s.pieces.push(piece);
      s.wake?.();
    });
    const n = nextShell++;
    shells.set(n, s);
    conn.send(new TextEncoder().encode(`\0size ${Number(a)} ${Number(b)}\n`));
    return n;
  }
  const s = shells.get(id);
  if (s === undefined) return null;
  if (op === "read") {
    if (s.pieces.length === 0) {
      await new Promise<void>((resolve) => {
        s.wake = resolve;
        setTimeout(resolve, 20_000);
      });
      s.wake = null;
    }
    const pieces = s.pieces.splice(0);
    if (pieces.includes(null)) {
      shells.delete(id);
      return null;
    }
    const all = new Uint8Array(pieces.reduce((n, p) => n + p!.length, 0));
    let at = 0;
    for (const p of pieces) {
      all.set(p!, at);
      at += p!.length;
    }
    return toB64(all);
  }
  if (op === "write") s.conn.send(fromB64(a as string));
  if (op === "size") s.conn.send(new TextEncoder().encode(`\0size ${Number(a)} ${Number(b)}\n`));
  if (op === "close") {
    s.conn.close();
    shells.delete(id);
  }
  return null;
}

say("starting the editor");
const base = `${location.origin}/code-oss/`;
(globalThis as { _VSCODE_FILE_ROOT?: string })._VSCODE_FILE_ROOT = `${base}out/`;
await import(/* @vite-ignore */ `${base}out/nls.messages.js`);
const workbench = await import(/* @vite-ignore */ `${base}out/vs/workbench/workbench.web.main.internal.js`);
const { create, URI } = workbench;
starting.remove();
create(document.body, {
  workspaceProvider: {
    workspace: { folderUri: URI.parse(`tidemark:${HOME}`) },
    trusted: true,
    open: async () => false,
  },
  additionalBuiltinExtensions: [URI.parse(`${location.origin}/tidemark-extension`)],
  commands: [
    { id: "tidemark.fs", handler: (_accessor: unknown, ...args: string[]) => fs(args[0], args[1], args[2]) },
    {
      id: "tidemark.shell",
      handler: (_accessor: unknown, op: string, id: number, a?: unknown, b?: unknown) => shell(op, id, a, b),
    },
  ],
  configurationDefaults: {
    "workbench.colorTheme": "Default Dark Modern",
    "terminal.integrated.defaultProfile.linux": "machine",
    "workbench.startupEditor": "none",
  },
  productConfiguration: { nameShort: "Tidemark", nameLong: "Tidemark code", applicationName: "tidemark" },
});
