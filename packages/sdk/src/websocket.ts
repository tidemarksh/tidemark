// A WebSocket client (RFC 6455) over a TCP connection the page opened to a guest's server: the upgrade request, then
// frames (the client's masked, as the protocol asks; pings answered). For a program that speaks WebSocket to a server
// in the guest, as Code OSS's workbench speaks to its server.

import type { GuestConnection } from "@tidemarksh/machine";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const TEXT = 1;
const BINARY = 2;
const CLOSE = 8;
const PING = 9;
const PONG = 10;

export interface GuestWebSocket {
  /** a message: a string as a text message, bytes as a binary one */
  send(data: Uint8Array | string): void;
  /** a message's bytes (a text message's as UTF-8, `text` true) */
  onMessage(listener: (data: Uint8Array, text: boolean) => void): () => void;
  /** the subprotocol the server chose ("" if none) */
  readonly protocol: string;
  /** the server closed it, or the connection ended */
  onClose(listener: (code: number, reason: string) => void): () => void;
  close(code?: number): void;
}

function frame(opcode: number, payload: Uint8Array): Uint8Array {
  const n = payload.length;
  const head = n < 126 ? 2 : n < 65536 ? 4 : 10;
  const out = new Uint8Array(head + 4 + n);
  out[0] = 0x80 | opcode;
  if (n < 126) out[1] = 0x80 | n;
  else if (n < 65536) {
    out[1] = 0x80 | 126;
    out[2] = n >> 8;
    out[3] = n & 0xff;
  } else {
    out[1] = 0x80 | 127;
    new DataView(out.buffer).setBigUint64(2, BigInt(n));
  }
  const mask = crypto.getRandomValues(new Uint8Array(4));
  out.set(mask, head);
  for (let i = 0; i < n; i++) out[head + 4 + i] = payload[i] ^ mask[i & 3];
  return out;
}

/** Upgrade the connection to a WebSocket at `path` (the request's Host: `host`), offering `protocols`. */
export function connectWebSocket(
  conn: GuestConnection,
  path: string,
  host: string,
  protocols: string[] = [],
): Promise<GuestWebSocket> {
  const key = btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(16))));
  const messages = new Set<(data: Uint8Array, text: boolean) => void>();
  // (what came before anyone listened: the first message may come with the upgrade's answer)
  const early: [Uint8Array, boolean][] = [];
  const closes = new Set<(code: number, reason: string) => void>();
  let buffered: Uint8Array = new Uint8Array(0);
  let upgraded = false;
  let closed = false;
  // a message's fragments, until its last, and whether it is text
  let parts: Uint8Array[] = [];
  let partsText = false;
  let protocol = "";
  const end = (code: number, reason: string) => {
    if (closed) return;
    closed = true;
    for (const l of closes) l(code, reason);
    conn.close();
  };
  const socket: GuestWebSocket = {
    send: (data) => {
      if (!closed) conn.send(typeof data === "string" ? frame(TEXT, encoder.encode(data)) : frame(BINARY, data));
    },
    onMessage: (l) => {
      messages.add(l);
      for (const [m, text] of early.splice(0)) l(m, text);
      return () => messages.delete(l);
    },
    get protocol() {
      return protocol;
    },
    onClose: (l) => {
      closes.add(l);
      return () => closes.delete(l);
    },
    close: (code = 1000) => {
      if (closed) return;
      conn.send(frame(CLOSE, new Uint8Array([code >> 8, code & 0xff])));
      end(code, "");
    },
  };
  /** Take the frames that are whole in what came. */
  const frames = () => {
    for (;;) {
      if (buffered.length < 2) return;
      const fin = (buffered[0] & 0x80) !== 0;
      const opcode = buffered[0] & 0x0f;
      let n = buffered[1] & 0x7f;
      let at = 2;
      if (n === 126) {
        if (buffered.length < 4) return;
        n = (buffered[2] << 8) | buffered[3];
        at = 4;
      } else if (n === 127) {
        if (buffered.length < 10) return;
        n = Number(new DataView(buffered.buffer, buffered.byteOffset + 2, 8).getBigUint64(0));
        at = 10;
      }
      // (a server does not mask; a masked frame's key is skipped and applied)
      const masked = (buffered[1] & 0x80) !== 0;
      const mask = masked ? buffered.subarray(at, at + 4) : null;
      if (masked) at += 4;
      if (buffered.length < at + n) return;
      const payload = buffered.slice(at, at + n);
      if (mask !== null) for (let i = 0; i < n; i++) payload[i] ^= mask[i & 3];
      buffered = buffered.slice(at + n);
      if (opcode === PING) conn.send(frame(PONG, payload));
      else if (opcode === CLOSE) {
        const code = payload.length >= 2 ? (payload[0] << 8) | payload[1] : 1005;
        end(code, decoder.decode(payload.subarray(2)));
        return;
      } else if (opcode === TEXT || opcode === BINARY || opcode === 0) {
        if (opcode !== 0) partsText = opcode === TEXT;
        parts.push(payload);
        if (fin) {
          const whole = parts.length === 1 ? parts[0] : concat(parts);
          parts = [];
          if (messages.size === 0) early.push([whole, partsText]);
          for (const l of messages) l(whole, partsText);
        }
      }
    }
  };
  return new Promise((resolve, reject) => {
    conn.onData((piece) => {
      if (piece === null) {
        if (!upgraded) reject(new Error("the guest's server ended the connection before it upgraded"));
        end(1006, "the connection ended");
        return;
      }
      buffered = concat([buffered, piece]);
      if (!upgraded) {
        const head = indexOfEnd(buffered);
        if (head < 0) return;
        const answer = decoder.decode(buffered.subarray(0, head));
        buffered = buffered.slice(head + 4);
        if (!answer.startsWith("HTTP/1.1 101")) {
          reject(new Error(`the guest's server did not upgrade: ${answer.split("\r\n")[0]}`));
          conn.close();
          return;
        }
        upgraded = true;
        protocol = /\r\nsec-websocket-protocol:\s*([^\r]*)/i.exec(answer)?.[1].trim() ?? "";
        resolve(socket);
      }
      frames();
    });
    conn.send(
      encoder.encode(
        `GET ${path} HTTP/1.1\r\nHost: ${host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n` +
          `Sec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n` +
          (protocols.length > 0 ? `Sec-WebSocket-Protocol: ${protocols.join(", ")}\r\n` : "") +
          "\r\n",
      ),
    );
  });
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

/** Where the answer's head ends (its blank line), or -1. */
function indexOfEnd(bytes: Uint8Array): number {
  for (let i = 0; i + 3 < bytes.length; i++) {
    if (bytes[i] === 13 && bytes[i + 1] === 10 && bytes[i + 2] === 13 && bytes[i + 3] === 10) return i;
  }
  return -1;
}
