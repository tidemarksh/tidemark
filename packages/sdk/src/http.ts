// HTTP/1.1 to a guest's server over a connection the page opened to it: one request a connection
// (`Connection: close`), its answer read to the end (`fetchOver`) or passed on as it comes (`requestStream`, the
// portal's).

import type { GuestConnection } from "@tidemarksh/machine";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function concat(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

function indexOf(bytes: Uint8Array, needle: Uint8Array, from = 0): number {
  outer: for (let i = from; i + needle.length <= bytes.length; i++) {
    for (let j = 0; j < needle.length; j++) if (bytes[i + j] !== needle[j]) continue outer;
    return i;
  }
  return -1;
}

const CRLF = encoder.encode("\r\n");
const END_OF_HEAD = encoder.encode("\r\n\r\n");

/** A chunked body (RFC 9112 7.1), its chunks joined. */
function unchunk(body: Uint8Array): Uint8Array {
  const parts: Uint8Array[] = [];
  let at = 0;
  for (;;) {
    const line = indexOf(body, CRLF, at);
    if (line < 0) throw new Error("the guest's answer ends inside a chunk's size");
    const size = parseInt(decoder.decode(body.subarray(at, line)).split(";")[0].trim(), 16);
    if (!Number.isFinite(size)) throw new Error("the guest's answer has a chunk of no size");
    at = line + 2;
    if (size === 0) return concat(parts);
    if (at + size > body.length) throw new Error("the guest's answer ends inside a chunk");
    parts.push(body.subarray(at, at + size));
    at += size + 2;
  }
}

/** The guest's answer: its bytes, read until the guest ends the connection. */
function readAll(conn: GuestConnection): Promise<Uint8Array> {
  return new Promise((resolve) => {
    const parts: Uint8Array[] = [];
    const off = conn.onData((piece) => {
      if (piece !== null) {
        parts.push(piece);
        return;
      }
      off();
      resolve(concat(parts));
    });
  });
}

/** Send the request for `path` on `conn` (to the guest's `port`) and read its answer. `init.signal` gives up on it
 *  (the connection is closed): a server that does not answer, or a guest not reachable yet, is not waited for. */
export async function fetchOver(
  conn: GuestConnection,
  port: number,
  path: string,
  init: RequestInit = {},
): Promise<Response> {
  const answer = readAll(conn);
  const headers = new Headers(init.headers);
  if (!headers.has("host")) headers.set("host", `localhost:${port}`);
  headers.set("connection", "close");
  let body: Uint8Array = new Uint8Array(0);
  if (typeof init.body === "string") body = encoder.encode(init.body);
  else if (init.body instanceof Uint8Array) body = init.body;
  else if (init.body instanceof ArrayBuffer) body = new Uint8Array(init.body);
  else if (init.body != null) throw new Error("a body is sent as a string, a Uint8Array or an ArrayBuffer");
  if (body.length > 0 || (init.method ?? "GET") !== "GET") headers.set("content-length", String(body.length));
  let head = `${init.method ?? "GET"} ${path} HTTP/1.1\r\n`;
  headers.forEach((value, name) => (head += `${name}: ${value}\r\n`));
  conn.send(concat([encoder.encode(head + "\r\n"), body]));
  const signal = init.signal;
  let bytes: Uint8Array;
  try {
    bytes =
      signal == null
        ? await answer
        : await new Promise<Uint8Array>((resolve, reject) => {
            const abort = () => reject(signal.reason ?? new DOMException("the request was aborted", "AbortError"));
            if (signal.aborted) abort();
            signal.addEventListener("abort", abort, { once: true });
            answer.then(resolve, reject).finally(() => signal.removeEventListener("abort", abort));
          });
  } finally {
    conn.close();
  }
  const end = indexOf(bytes, END_OF_HEAD);
  if (end < 0) throw new Error("the guest's server ended without an answer");
  const lines = decoder.decode(bytes.subarray(0, end)).split("\r\n");
  const status = /^HTTP\/1\.[01] (\d{3}) ?(.*)$/.exec(lines[0]);
  if (status === null) throw new Error(`the guest's server answered what is not HTTP: ${lines[0].slice(0, 80)}`);
  const answered = new Headers();
  for (const line of lines.slice(1)) {
    const colon = line.indexOf(":");
    if (colon > 0) answered.append(line.slice(0, colon).trim(), line.slice(colon + 1).trim());
  }
  let content = bytes.subarray(end + 4);
  if (answered.get("transfer-encoding")?.toLowerCase().includes("chunked")) content = unchunk(content);
  else if (answered.has("content-length")) content = content.subarray(0, Number(answered.get("content-length")));
  const code = Number(status[1]);
  // (a status without a body takes none)
  const empty = code === 101 || code === 204 || code === 205 || code === 304 || init.method === "HEAD";
  return new Response(empty ? null : content.slice(), { status: code, statusText: status[2], headers: answered });
}

/** A request to a guest's server, as the portal passes it on: its method, path (with the query), headers and body. */
export interface StreamRequest {
  method: string;
  path: string;
  headers: [string, string][];
  body: Uint8Array | null;
}

/** The answer's head, and its body as it comes (none for a status that has none). */
export interface StreamAnswer {
  status: number;
  statusText: string;
  headers: [string, string][];
  body: ReadableStream<Uint8Array> | null;
}

/** Headers of one connection, which the request on the guest's connection sets itself. */
const HOP = new Set(["connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "proxy-connection"]);

/**
 * Send `request` on `conn` (to the guest's `port`; its Host is `localhost:<port>`, which servers that check it take)
 * and give back the answer's head as soon as it has come, its body as it comes: a length's, a chunked one's chunks,
 * or what comes until the guest ends the connection.
 */
export function requestStream(conn: GuestConnection, port: number, request: StreamRequest): Promise<StreamAnswer> {
  const body = request.body ?? new Uint8Array(0);
  let head = `${request.method} ${request.path} HTTP/1.1\r\nhost: localhost:${port}\r\nconnection: close\r\n`;
  for (const [name, value] of request.headers) {
    const n = name.toLowerCase();
    if (n !== "host" && n !== "content-length" && !HOP.has(n)) head += `${name}: ${value}\r\n`;
  }
  if (body.length > 0 || (request.method !== "GET" && request.method !== "HEAD")) {
    head += `content-length: ${body.length}\r\n`;
  }
  return new Promise((resolve, reject) => {
    let buffered: Uint8Array = new Uint8Array(0);
    let answered = false;
    let sink: ReadableStreamDefaultController<Uint8Array> | null = null;
    // the body: by its length (remaining), chunked (the state of the chunk being read), or to the connection's end
    let remaining = -1;
    let chunked = false;
    let chunkLeft = 0;
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      sink?.close();
      conn.close();
    };
    const give = (bytes: Uint8Array) => {
      if (bytes.length > 0) sink?.enqueue(bytes.slice());
    };
    /** Pass on what of the body is whole in what came. */
    const pour = () => {
      if (!chunked) {
        if (remaining < 0) {
          give(buffered);
          buffered = new Uint8Array(0);
          return;
        }
        const take = buffered.subarray(0, remaining);
        give(take);
        remaining -= take.length;
        buffered = buffered.slice(take.length);
        if (remaining === 0) finish();
        return;
      }
      for (;;) {
        if (chunkLeft > 0) {
          const take = buffered.subarray(0, chunkLeft);
          give(take);
          chunkLeft -= take.length;
          buffered = buffered.slice(take.length);
          if (chunkLeft > 0) return;
          // (the chunk's CRLF)
          chunkLeft = -2;
        }
        if (chunkLeft === -2) {
          if (buffered.length < 2) return;
          buffered = buffered.slice(2);
          chunkLeft = 0;
        }
        const line = indexOf(buffered, CRLF);
        if (line < 0) return;
        const size = parseInt(decoder.decode(buffered.subarray(0, line)).split(";")[0].trim(), 16);
        buffered = buffered.slice(line + 2);
        if (!Number.isFinite(size) || size === 0) {
          finish();
          return;
        }
        chunkLeft = size;
      }
    };
    conn.onData((piece) => {
      if (piece === null) {
        if (!answered) reject(new Error("the guest's server ended without an answer"));
        finish();
        return;
      }
      buffered = concat([buffered, piece]);
      if (!answered) {
        const end = indexOf(buffered, END_OF_HEAD);
        if (end < 0) return;
        const lines = decoder.decode(buffered.subarray(0, end)).split("\r\n");
        const status = /^HTTP\/1\.[01] (\d{3}) ?(.*)$/.exec(lines[0]);
        if (status === null) {
          reject(new Error(`the guest's server answered what is not HTTP: ${lines[0].slice(0, 80)}`));
          conn.close();
          return;
        }
        answered = true;
        buffered = buffered.slice(end + 4);
        const headers: [string, string][] = [];
        for (const line of lines.slice(1)) {
          const colon = line.indexOf(":");
          if (colon > 0) headers.push([line.slice(0, colon).trim(), line.slice(colon + 1).trim()]);
        }
        const get = (n: string) => headers.find(([k]) => k.toLowerCase() === n)?.[1];
        const code = Number(status[1]);
        const empty = code === 204 || code === 205 || code === 304 || request.method === "HEAD";
        chunked = get("transfer-encoding")?.toLowerCase().includes("chunked") ?? false;
        remaining = chunked || get("content-length") === undefined ? -1 : Number(get("content-length"));
        const stream = empty
          ? null
          : new ReadableStream<Uint8Array>({
              start: (c) => {
                sink = c;
              },
              cancel: () => {
                finished = true;
                conn.close();
              },
            });
        resolve({
          status: code,
          statusText: status[2],
          headers: headers.filter(([k]) => !HOP.has(k.toLowerCase())),
          body: stream,
        });
        if (empty || remaining === 0) {
          finish();
          return;
        }
      }
      pour();
    });
    conn.send(concat([encoder.encode(head + "\r\n"), body]));
  });
}
