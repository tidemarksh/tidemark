// The QEMU guest agent (qemu-ga) of a machine, over its port `org.qemu.guest_agent.0`: commands run and files read
// and written in the guest. The agent speaks JSON, one command at a time: a command is an object, each answer an
// object on a line of its own, in order (qemu's `docs/interop/qemu-ga-ref`). The port is a byte stream: what the
// page sends may reach an agent that is starting, or one that holds half of an earlier command, so the first command
// is `guest-sync-delimited`, whose answer follows a 0xFF byte the agent sends first.

/** The bytes to and from the agent's port. */
export interface AgentPort {
  send(bytes: Uint8Array): void;
  /** Called with what the agent wrote; returns a function that stops it. */
  onData(listener: (bytes: Uint8Array) => void): () => void;
}

/** What a command run in the guest did. */
export interface ExecResult {
  code: number;
  stdout: Uint8Array;
  stderr: Uint8Array;
  /** the agent kept only the first 16 MiB of an output */
  truncated: boolean;
}

export interface ExecOptions {
  /** the working directory (default: the agent's, `/`) */
  cwd?: string;
  /** `NAME=value` pairs added to the agent's environment */
  env?: Record<string, string>;
  /** what the command reads on its standard input */
  input?: Uint8Array | string;
}

/** The agent answered with an error. */
export class AgentError extends Error {
  constructor(
    readonly kind: string,
    message: string,
  ) {
    super(message);
  }
}

/** How long the sync waits for the agent's answer, in milliseconds: none in that time, there is no agent (yet: it may
 *  be installed later), and the next command syncs again. */
const SYNC_MS = 3000;
/** How long to wait between looks at whether a command finished, in milliseconds: short at first, then longer. */
const POLL = [5, 10, 20, 50, 100, 200];
/** The most the agent reads or writes of a file in one command (its limit is 48 MiB). */
const CHUNK = 1 << 20;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function toBase64(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

function fromBase64(text: string | undefined): Uint8Array {
  if (!text) return new Uint8Array(0);
  const s = atob(text);
  const bytes = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) bytes[i] = s.charCodeAt(i);
  return bytes;
}

function concat(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

interface Waiting {
  resolve(value: unknown): void;
  reject(error: Error): void;
}

export class Agent {
  private buffered = "";
  /** the answer to the sync command has not come: everything before its 0xFF is dropped */
  private syncing = false;
  private readonly waiting: Waiting[] = [];
  /** commands go one after another */
  private queue: Promise<unknown> = Promise.resolve();
  private synced = false;
  private stop: () => void;

  constructor(private readonly port: AgentPort) {
    this.stop = port.onData((bytes) => this.take(bytes));
  }

  close(): void {
    this.stop();
    for (const w of this.waiting.splice(0)) w.reject(new Error("the agent's port was closed"));
  }

  /** Whether the agent answers: it runs in the guest and the port is open. */
  async ping(): Promise<void> {
    await this.command("guest-ping");
  }

  /** Run `path` with `args` in the guest and wait until it ends. */
  async exec(path: string, args: string[] = [], options: ExecOptions = {}): Promise<ExecResult> {
    let program = path;
    let arg = args;
    if (options.cwd !== undefined) {
      // (the agent has no working directory of its own to give: a shell changes to it, then runs the program)
      program = "/bin/sh";
      arg = ["-c", 'cd "$0" && exec "$@"', options.cwd, path, ...args];
    }
    const input = typeof options.input === "string" ? encoder.encode(options.input) : options.input;
    const started = (await this.command("guest-exec", {
      path: program,
      arg,
      env: options.env ? Object.entries(options.env).map(([k, v]) => `${k}=${v}`) : undefined,
      "input-data": input ? toBase64(input) : undefined,
      "capture-output": true,
    })) as { pid: number };
    for (let k = 0; ; k++) {
      const s = (await this.command("guest-exec-status", { pid: started.pid })) as {
        exited: boolean;
        exitcode?: number;
        signal?: number;
        "out-data"?: string;
        "err-data"?: string;
        "out-truncated"?: boolean;
        "err-truncated"?: boolean;
      };
      if (s.exited) {
        return {
          code: s.exitcode ?? 128 + (s.signal ?? 0),
          stdout: fromBase64(s["out-data"]),
          stderr: fromBase64(s["err-data"]),
          truncated: Boolean(s["out-truncated"] || s["err-truncated"]),
        };
      }
      await sleep(POLL[Math.min(k, POLL.length - 1)]);
    }
  }

  /** The file at `path` in the guest. */
  async readFile(path: string): Promise<Uint8Array> {
    const handle = (await this.command("guest-file-open", { path, mode: "r" })) as number;
    try {
      const parts: Uint8Array[] = [];
      for (;;) {
        const r = (await this.command("guest-file-read", { handle, count: CHUNK })) as {
          count: number;
          "buf-b64": string;
          eof: boolean;
        };
        parts.push(fromBase64(r["buf-b64"]));
        if (r.eof || r.count === 0) return concat(parts);
      }
    } finally {
      await this.command("guest-file-close", { handle });
    }
  }

  /** Write `data` to the file at `path` in the guest, made or replaced. */
  async writeFile(path: string, data: Uint8Array | string): Promise<void> {
    const bytes = typeof data === "string" ? encoder.encode(data) : data;
    const handle = (await this.command("guest-file-open", { path, mode: "w" })) as number;
    try {
      for (let at = 0; at < bytes.length;) {
        const r = (await this.command("guest-file-write", {
          handle,
          "buf-b64": toBase64(bytes.subarray(at, at + CHUNK)),
        })) as { count: number };
        at += r.count;
      }
    } finally {
      await this.command("guest-file-close", { handle });
    }
  }

  /** Send a command and wait for its answer (after a sync, the first time). */
  command(execute: string, args?: Record<string, unknown>): Promise<unknown> {
    const run = async () => {
      if (!this.synced) {
        const id = Math.floor(Math.random() * 0x7fff_ffff);
        this.syncing = true;
        // (0xFF first: an agent that holds part of a command drops it)
        this.port.send(new Uint8Array([0xff]));
        const answer = this.ask({ execute: "guest-sync-delimited", arguments: { id } });
        let timer: ReturnType<typeof setTimeout> | undefined;
        const silent = new Promise<never>((_, reject) => {
          timer = setTimeout(() => {
            // (what was sent goes unanswered: forgotten, so the next sync's answer is the next sync's)
            this.waiting.splice(0);
            this.syncing = false;
            reject(new AgentError("NoAgent", "the guest agent does not answer (it is not installed or not started)"));
          }, SYNC_MS);
        });
        const got = await Promise.race([answer, silent]).finally(() => clearTimeout(timer));
        if (got !== id) throw new AgentError("Sync", `the agent answered the sync with ${String(got)}, not ${id}`);
        this.synced = true;
      }
      return this.ask({ execute, arguments: args });
    };
    const result = this.queue.then(run, run);
    this.queue = result.catch(() => {});
    return result;
  }

  private ask(message: unknown): Promise<unknown> {
    return new Promise((resolve, reject) => {
      this.waiting.push({ resolve, reject });
      this.port.send(encoder.encode(JSON.stringify(message) + "\n"));
    });
  }

  private take(bytes: Uint8Array): void {
    let from = 0;
    if (this.syncing) {
      const at = bytes.indexOf(0xff);
      if (at < 0) return;
      this.syncing = false;
      this.buffered = "";
      from = at + 1;
    }
    this.buffered += decoder.decode(bytes.subarray(from), { stream: true });
    for (let end = this.buffered.indexOf("\n"); end >= 0; end = this.buffered.indexOf("\n")) {
      const line = this.buffered.slice(0, end).trim();
      this.buffered = this.buffered.slice(end + 1);
      if (line === "") continue;
      const waiting = this.waiting.shift();
      if (!waiting) continue;
      let answer: { return?: unknown; error?: { class: string; desc: string } };
      try {
        answer = JSON.parse(line);
      } catch {
        waiting.reject(new AgentError("Parse", `the agent answered what is not JSON: ${line.slice(0, 200)}`));
        continue;
      }
      if (answer.error) waiting.reject(new AgentError(answer.error.class, answer.error.desc));
      else waiting.resolve(answer.return);
    }
  }
}
