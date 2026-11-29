import { describe, expect, it } from "vite-plus/test";

import { Agent, AgentError, type AgentPort } from "./agent.ts";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** An agent in a guest, as qemu-ga answers: a file system in memory, and commands that end at once. It answers in
 *  pieces of `piece` bytes, and starts with `stale` (bytes of an earlier answer the port still held); with `absent`,
 *  it does not run until `start()` (what is sent before is lost, as on a port nobody has open). */
function guest(options: { piece?: number; stale?: string; absent?: boolean } = {}) {
  let running = !options.absent;
  const files = new Map<string, Uint8Array>([["/etc/hostname", encoder.encode("vm\n")]]);
  const handles = new Map<number, { path: string; at: number; data: Uint8Array[] }>();
  const runs = new Map<number, { code: number; out: string; err: string }>();
  let next = 1000;
  let listener: (bytes: Uint8Array) => void = () => {};
  let pending = "";
  const commands: string[] = [];
  const reply = (text: string) => {
    const bytes = encoder.encode(text);
    const piece = options.piece ?? bytes.length;
    for (let at = 0; at < bytes.length; at += piece) listener(bytes.subarray(at, at + piece));
  };
  const answer = (message: { execute: string; arguments?: Record<string, unknown> }) => {
    const a = message.arguments ?? {};
    commands.push(message.execute);
    const ok = (value: unknown) => reply(JSON.stringify({ return: value }) + "\n");
    switch (message.execute) {
      case "guest-sync-delimited":
        reply(options.stale ?? "");
        listener(new Uint8Array([0xff]));
        return ok(a.id);
      case "guest-ping":
        return ok({});
      case "guest-exec": {
        const args = a.arg as string[];
        const pid = next++;
        const text = `${a.path as string} ${args.join(" ")}`;
        runs.set(pid, { code: args.includes("false") ? 1 : 0, out: text, err: "" });
        return ok({ pid });
      }
      case "guest-exec-status": {
        const r = runs.get(a.pid as number)!;
        return ok({
          exited: true,
          exitcode: r.code,
          "out-data": btoa(r.out),
        });
      }
      case "guest-file-open": {
        const path = a.path as string;
        if (a.mode === "r" && !files.has(path)) {
          return reply(
            JSON.stringify({ error: { class: "GenericError", desc: `failed to open file '${path}'` } }) + "\n",
          );
        }
        const handle = next++;
        handles.set(handle, { path, at: 0, data: [] });
        return ok(handle);
      }
      case "guest-file-read": {
        const h = handles.get(a.handle as number)!;
        const data = files.get(h.path)!;
        const chunk = data.subarray(h.at, h.at + 2);
        h.at += chunk.length;
        return ok({ count: chunk.length, "buf-b64": btoa(String.fromCharCode(...chunk)), eof: h.at >= data.length });
      }
      case "guest-file-write": {
        const h = handles.get(a.handle as number)!;
        const bytes = Uint8Array.from(atob(a["buf-b64"] as string), (c) => c.charCodeAt(0));
        h.data.push(bytes);
        return ok({ count: bytes.length, eof: false });
      }
      case "guest-file-close": {
        const h = handles.get(a.handle as number)!;
        if (h.data.length > 0) files.set(h.path, encoder.encode(h.data.map((d) => decoder.decode(d)).join("")));
        handles.delete(a.handle as number);
        return ok({});
      }
    }
  };
  const port: AgentPort = {
    send(bytes) {
      if (!running) return;
      // (a 0xFF the agent drops, as qemu-ga does: its parser starts over)
      pending += decoder.decode(bytes.filter((b) => b !== 0xff));
      for (let end = pending.indexOf("\n"); end >= 0; end = pending.indexOf("\n")) {
        const line = pending.slice(0, end);
        pending = pending.slice(end + 1);
        queueMicrotask(() => answer(JSON.parse(line)));
      }
    },
    onData(l) {
      listener = l;
      return () => {
        listener = () => {};
      };
    },
  };
  return { port, files, commands, start: () => (running = true) };
}

describe("Agent", () => {
  it("syncs first, dropping what the port held before the agent's 0xFF", async () => {
    const g = guest({ stale: '{"return": {"pid": 7}}\n{"ret' });
    const agent = new Agent(g.port);
    await agent.ping();
    expect(g.commands).toEqual(["guest-sync-delimited", "guest-ping"]);
  });

  it("says there is no agent when none answers, and finds it once it runs", async () => {
    const g = guest({ absent: true });
    const agent = new Agent(g.port);
    await expect(agent.ping()).rejects.toThrow(/does not answer/);
    g.start();
    await expect(agent.ping()).resolves.toBeUndefined();
  }, 10_000);

  it("runs a command and gives its exit code and output", async () => {
    const agent = new Agent(guest({ piece: 3 }).port);
    const r = await agent.exec("/bin/echo", ["hi"]);
    expect(r.code).toBe(0);
    expect(decoder.decode(r.stdout)).toBe("/bin/echo hi");
    expect((await agent.exec("/bin/false", ["false"])).code).toBe(1);
  });

  it("runs a command in a working directory through the shell", async () => {
    const agent = new Agent(guest().port);
    const r = await agent.exec("npm", ["test"], { cwd: "/srv/app" });
    expect(decoder.decode(r.stdout)).toBe('/bin/sh -c cd "$0" && exec "$@" /srv/app npm test');
  });

  it("reads and writes files, in pieces", async () => {
    const g = guest();
    const agent = new Agent(g.port);
    expect(decoder.decode(await agent.readFile("/etc/hostname"))).toBe("vm\n");
    await agent.writeFile("/tmp/x", "hello");
    expect(decoder.decode(g.files.get("/tmp/x"))).toBe("hello");
  });

  it("rejects with the agent's error, and goes on", async () => {
    const agent = new Agent(guest().port);
    await expect(agent.readFile("/nope")).rejects.toBeInstanceOf(AgentError);
    await expect(agent.ping()).resolves.toBeUndefined();
  });

  it("runs the commands of several callers one after another", async () => {
    const agent = new Agent(guest({ piece: 5 }).port);
    const [a, b] = await Promise.all([agent.exec("/bin/echo", ["a"]), agent.exec("/bin/echo", ["b"])]);
    expect(decoder.decode(a.stdout)).toBe("/bin/echo a");
    expect(decoder.decode(b.stdout)).toBe("/bin/echo b");
  });
});
