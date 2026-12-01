// The download thread: the download module (`tm-download-wasm`, built for WASI) and one WebSocket to the relay, for one
// request: check that the relay answers, check a URL (the server's answer), or download a URL into a file of the
// storage. The module speaks Wisp to the relay and TLS and HTTP over its streams; this thread carries the messages,
// writes the file, and gives the module what WASI asks for (randomness, the clock, a place for its error output).

import type { SyncAccessHandle } from "./storage.ts";
import { type FileAt, openFile } from "./file.ts";
import type { RelaySettings } from "./relay.ts";

export type DownloadRequest = { wasmUrl: string; relay: RelaySettings } & (
  | { op: "test" }
  | { op: "check"; url: string }
  | { op: "download"; url: string; at: FileAt }
);

export type DownloadReply =
  | { ok: true; value: null | number | { size: number | null; url: string } }
  | { ok: false; error: string }
  | { progress: number; total?: number };

const scope = globalThis as unknown as {
  onmessage: (event: MessageEvent<DownloadRequest>) => void;
  postMessage: (message: DownloadReply) => void;
};

const ENOSYS = 52;
const decoder = new TextDecoder();

scope.onmessage = (event) => {
  run(event.data).then(
    (value) => scope.postMessage({ ok: true, value }),
    (error: unknown) => scope.postMessage({ ok: false, error: error instanceof Error ? error.message : String(error) }),
  );
};

async function run(request: DownloadRequest): Promise<null | number | { size: number | null; url: string }> {
  const response = await fetch(request.wasmUrl);
  if (!response.ok) throw new Error(`cannot read the download module at ${request.wasmUrl}: ${response.status}`);
  const module = await WebAssembly.compile(await response.arrayBuffer());
  let memory: WebAssembly.Memory | undefined;
  const view = () => new DataView(memory!.buffer);
  const output: string[] = [];
  const wasi: Record<string, (...args: never[]) => number> = {
    random_get: (ptr: number, len: number) => {
      const out = new Uint8Array(memory!.buffer, ptr, len);
      // (at most 64 KiB a call)
      for (let at = 0; at < len; at += 65536) crypto.getRandomValues(out.subarray(at, Math.min(len, at + 65536)));
      return 0;
    },
    clock_time_get: (id: number, _precision: bigint, out: number) => {
      const ns = id === 0 ? BigInt(Date.now()) * 1_000_000n : BigInt(Math.round(performance.now() * 1e6));
      view().setBigUint64(out, ns, true);
      return 0;
    },
    fd_write: (_fd: number, iovs: number, count: number, written: number) => {
      let total = 0;
      for (let k = 0; k < count; k++) {
        const ptr = view().getUint32(iovs + 8 * k, true);
        const len = view().getUint32(iovs + 8 * k + 4, true);
        output.push(decoder.decode(new Uint8Array(memory!.buffer, ptr, len).slice()));
        total += len;
      }
      view().setUint32(written, total, true);
      return 0;
    },
    proc_exit: (code: number) => {
      throw new Error(`the download module stopped (${code}): ${output.join("").trim()}`);
    },
    environ_sizes_get: (count: number, size: number) => {
      view().setUint32(count, 0, true);
      view().setUint32(size, 0, true);
      return 0;
    },
    environ_get: () => 0,
  };
  for (const wanted of WebAssembly.Module.imports(module)) {
    if (wanted.module === "wasi_snapshot_preview1" && !(wanted.name in wasi)) wasi[wanted.name] = () => ENOSYS;
  }
  const instance = await WebAssembly.instantiate(module, { wasi_snapshot_preview1: wasi } as WebAssembly.Imports);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const x = instance.exports as Record<string, any>;
  memory = x.memory as WebAssembly.Memory;
  const put = (text: string): [number, number] => {
    const bytes = new TextEncoder().encode(text);
    const ptr = x.tm_alloc(bytes.length) >>> 0;
    new Uint8Array(memory!.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  };
  const url = request.op === "test" ? "" : request.url;
  const begun = x.tm_dl_begin(
    ...put(url),
    ...put(request.relay.user),
    ...put(request.relay.password),
    -1,
    request.op === "check" ? 1 : 0,
  );
  if (begun !== 0) throw new Error(output.join("").trim() || "this URL cannot be downloaded");
  const file: SyncAccessHandle | undefined =
    request.op === "download" ? await openFile(request.at, { create: true }) : undefined;

  return new Promise((resolve, reject) => {
    const ws = new WebSocket(request.relay.url, ["wisp-v2"]);
    ws.binaryType = "arraybuffer";
    const waiting: Uint8Array<ArrayBuffer>[] = [];
    const place = x.tm_alloc(8) >>> 0;
    let opened = false;
    let ended = false;
    let written = 0;
    let total: number | undefined;
    let finalUrl = url;
    let reported = 0;
    const finish = (error: Error | null, value: null | number | { size: number | null; url: string } = null) => {
      if (ended) return;
      ended = true;
      ws.onclose = null;
      ws.onerror = null;
      ws.close();
      file?.flush();
      file?.close();
      x.tm_dl_end();
      if (error === null) resolve(value);
      else reject(error);
    };
    const pump = () => {
      while (!ended) {
        const kind = x.tm_dl_next(place);
        if (kind === 0) return;
        const [ptr, len] = new Uint32Array(memory!.buffer, place, 2);
        const bytes = new Uint8Array(memory!.buffer, ptr, len).slice() as Uint8Array<ArrayBuffer>;
        if (kind === 1) {
          if (ws.readyState === WebSocket.OPEN) ws.send(bytes);
          else waiting.push(bytes);
        } else if (kind === 2) {
          file!.write(bytes, { at: written });
          written += len;
          if (written - reported >= 4 << 20) {
            reported = written;
            scope.postMessage({ progress: written, total });
          }
        } else if (kind === 3) {
          const t = x.tm_dl_total() as number;
          total = t >= 0 ? t : undefined;
          finalUrl = decoder.decode(bytes);
        } else if (kind === 4) {
          if (request.op === "download") {
            file!.truncate(written);
            scope.postMessage({ progress: written, total });
            finish(null, written);
          } else if (request.op === "check") finish(null, { size: total ?? null, url: finalUrl });
          else finish(null);
        } else if (kind === 5) {
          finish(new Error(decoder.decode(bytes)));
        }
      }
    };
    ws.onopen = () => {
      opened = true;
      for (const message of waiting.splice(0)) ws.send(message);
    };
    ws.onmessage = (event: MessageEvent<ArrayBuffer>) => {
      const data = new Uint8Array(event.data);
      const ptr = x.tm_alloc(data.length) >>> 0;
      new Uint8Array(memory!.buffer, ptr, data.length).set(data);
      x.tm_dl_message(ptr, data.length);
      x.tm_free(ptr, data.length);
      pump();
    };
    ws.onclose = () => {
      if (!opened) {
        finish(
          new Error(
            `Could not reach the relay at ${request.relay.url}: is it running, and does it serve pages of ${location.origin}?`,
          ),
        );
        return;
      }
      x.tm_dl_disconnected();
      pump();
      finish(new Error("the connection to the relay closed"));
    };
    pump();
  });
}
