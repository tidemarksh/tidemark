import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { Socket } from "node:net";
import type { GuestConnection } from "@tidemarksh/machine";
import { describe, expect, it } from "vite-plus/test";

import { connectWebSocket } from "./websocket.ts";

/** A GuestConnection over a real TCP socket, as the portal gives one. */
function tcp(port: number): Promise<GuestConnection> {
  return new Promise((resolve) => {
    const s = new Socket();
    const listeners = new Set<(b: Uint8Array | null) => void>();
    s.on("data", (d: Buffer) => listeners.forEach((l) => l(new Uint8Array(d))));
    s.on("end", () => listeners.forEach((l) => l(null)));
    s.connect(port, "127.0.0.1", () =>
      resolve({
        send: (b) => s.write(b),
        onData: (l) => {
          listeners.add(l);
          return () => listeners.delete(l);
        },
        close: () => s.end(),
      }),
    );
  });
}

/** Node's own server (`ws` is not here): an echo server written on the upgrade event, as a real one speaks. */
function echoServer(): Promise<{ port: number; close: () => void }> {
  return new Promise((resolve) => {
    const server = createServer();
    server.on("upgrade", async (req, socket) => {
      const { createHash } = await import("node:crypto");
      const accept = createHash("sha1")
        .update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
        .digest("base64");
      // (the first subprotocol offered, if any)
      const offered = req.headers["sec-websocket-protocol"]?.split(",")[0].trim();
      socket.write(
        `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n` +
          (offered ? `Sec-WebSocket-Protocol: ${offered}\r\n` : "") +
          "\r\n",
      );
      // a ping first, and the path asked for as a text message in two fragments
      socket.write(Buffer.from([0x89, 0]));
      const path = Buffer.from(req.url ?? "");
      socket.write(Buffer.concat([Buffer.from([0x01, 3]), path.subarray(0, 3)]));
      socket.write(Buffer.concat([Buffer.from([0x80, path.length - 3]), path.subarray(3)]));
      let rest = Buffer.alloc(0);
      socket.on("data", (d: Buffer) => {
        rest = Buffer.concat([rest, d]);
        for (;;) {
          if (rest.length < 2) return;
          const opcode = rest[0] & 15;
          let n = rest[1] & 127;
          let at = 2;
          if (n === 126) {
            n = rest.readUInt16BE(2);
            at = 4;
          } else if (n === 127) {
            n = Number(rest.readBigUInt64BE(2));
            at = 10;
          }
          if (rest.length < at + 4 + n) return;
          const mask = rest.subarray(at, at + 4);
          const payload = Buffer.from(rest.subarray(at + 4, at + 4 + n));
          for (let i = 0; i < n; i++) payload[i] ^= mask[i & 3];
          rest = rest.subarray(at + 4 + n);
          if (opcode === 10) continue;
          if (opcode === 8) {
            socket.end(Buffer.from([0x88, 2, payload[0], payload[1]]));
            return;
          }
          // echo, unmasked, a text message as text, with the length's form the payload needs
          const first = 0x80 | opcode;
          const head =
            n < 126
              ? Buffer.from([first, n])
              : n < 65536
                ? Buffer.from([first, 126, n >> 8, n & 255])
                : Buffer.concat([Buffer.from([first, 127]), Buffer.alloc(8)]);
          if (n >= 65536) head.writeBigUInt64BE(BigInt(n), 2);
          socket.write(Buffer.concat([head, payload]));
        }
      });
    });
    server.listen(0, "127.0.0.1", () =>
      resolve({ port: (server.address() as AddressInfo).port, close: () => server.close() }),
    );
  });
}

describe("connectWebSocket", () => {
  it("upgrades, answers a ping, joins fragments, and carries messages of every length's form", async () => {
    const server = await echoServer();
    const ws = await connectWebSocket(await tcp(server.port), "/path?x=1", "localhost");
    const got: Uint8Array[] = [];
    let wake = () => {};
    ws.onMessage((m) => {
      got.push(m);
      wake();
    });
    const until = async (n: number) => {
      while (got.length < n) await new Promise<void>((r) => (wake = r));
    };
    await until(1);
    expect(new TextDecoder().decode(got[0])).toBe("/path?x=1");
    const sizes = [5, 300, 70000];
    for (const size of sizes) ws.send(new Uint8Array(size).fill(size & 255));
    await until(4);
    expect(got.slice(1).map((m) => [m.length, m[0]])).toEqual(sizes.map((s) => [s, s & 255]));
    const closed = new Promise<number>((r) => ws.onClose((code) => r(code)));
    ws.close(1000);
    expect(await closed).toBe(1000);
    server.close();
  });

  it("tells text messages from binary ones, sends a string as text, and offers subprotocols", async () => {
    const server = await echoServer();
    const ws = await connectWebSocket(await tcp(server.port), "/text", "localhost", ["chat", "superchat"]);
    expect(ws.protocol).toBe("chat");
    const got: [string, boolean][] = [];
    let wake = () => {};
    ws.onMessage((m, text) => {
      got.push([new TextDecoder().decode(m), text]);
      wake();
    });
    const until = async (n: number) => {
      while (got.length < n) await new Promise<void>((r) => (wake = r));
    };
    ws.send("héllo");
    ws.send(new TextEncoder().encode("bytes"));
    await until(3);
    expect(got).toEqual([
      ["/text", true],
      ["héllo", true],
      ["bytes", false],
    ]);
    ws.close();
    server.close();
  });

  it("refuses a server that does not upgrade", async () => {
    const server = createServer((_, res) => res.end("no"));
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const conn = await tcp((server.address() as AddressInfo).port);
    await expect(connectWebSocket(conn, "/", "localhost")).rejects.toThrow(/did not upgrade/);
    server.close();
  });
});
