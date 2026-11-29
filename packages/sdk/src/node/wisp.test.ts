import { createServer } from "node:net";
import { createSocket } from "node:dgram";
import { describe, expect, it } from "vite-plus/test";

import { InProcessRelay } from "./wisp.ts";

function packet(type: number, stream: number, payload: Uint8Array): Uint8Array {
  const out = new Uint8Array(5 + payload.length);
  out[0] = type;
  new DataView(out.buffer).setUint32(1, stream, true);
  out.set(payload, 5);
  return out;
}

function connect(kind: number, port: number, host: string): Uint8Array {
  const name = new TextEncoder().encode(host);
  const p = new Uint8Array(3 + name.length);
  p[0] = kind;
  new DataView(p.buffer).setUint16(1, port, true);
  p.set(name, 3);
  return p;
}

/** The relay's packets, as (type, stream, payload). */
function opened() {
  const relay = new InProcessRelay("inprocess:");
  const got: { type: number; stream: number; payload: Uint8Array }[] = [];
  let wake = () => {};
  relay.onmessage = ({ data }) => {
    const b = new Uint8Array(data);
    got.push({ type: b[0], stream: new DataView(data).getUint32(1, true), payload: b.subarray(5) });
    wake();
  };
  const until = async (test: () => boolean) => {
    while (!test()) await new Promise<void>((resolve) => (wake = resolve));
  };
  return { relay, got, until };
}

describe("InProcessRelay", () => {
  it("opens as a v1 Wisp server: CONTINUE on stream 0 with the credit", async () => {
    const { relay, got, until } = opened();
    await until(() => got.length > 0);
    expect(relay.readyState).toBe(InProcessRelay.OPEN);
    expect(got[0].type).toBe(0x03);
    expect(got[0].stream).toBe(0);
    relay.close();
  });

  it("carries a TCP stream both ways, and closes it when the host does", async () => {
    const server = createServer((s) => s.on("data", (d: Buffer) => s.end(Buffer.concat([Buffer.from("echo:"), d]))));
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as { port: number }).port;
    const { relay, got, until } = opened();
    await until(() => got.length > 0);
    relay.send(packet(0x01, 7, connect(0x01, port, "127.0.0.1")));
    relay.send(packet(0x02, 7, new TextEncoder().encode("hi")));
    await until(() => got.some((p) => p.type === 0x04 && p.stream === 7));
    const data = got.filter((p) => p.type === 0x02 && p.stream === 7).map((p) => new TextDecoder().decode(p.payload));
    expect(data.join("")).toBe("echo:hi");
    expect(got.find((p) => p.type === 0x04)!.payload[0]).toBe(0x02);
    relay.close();
    server.close();
  });

  it("says a refused connection is refused", async () => {
    const server = createServer();
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as { port: number }).port;
    await new Promise<void>((resolve) => server.close(() => resolve()));
    const { relay, got, until } = opened();
    await until(() => got.length > 0);
    relay.send(packet(0x01, 3, connect(0x01, port, "127.0.0.1")));
    await until(() => got.some((p) => p.type === 0x04 && p.stream === 3));
    expect(got.find((p) => p.type === 0x04)!.payload[0]).toBe(0x44);
    relay.close();
  });

  it("carries UDP datagrams both ways", async () => {
    const echo = createSocket("udp4");
    echo.on("message", (m, from) => echo.send(Buffer.concat([Buffer.from("re:"), m]), from.port, from.address));
    await new Promise<void>((resolve) => echo.bind(0, "127.0.0.1", resolve));
    const { relay, got, until } = opened();
    await until(() => got.length > 0);
    relay.send(packet(0x01, 9, connect(0x02, echo.address().port, "127.0.0.1")));
    relay.send(packet(0x02, 9, new TextEncoder().encode("dns?")));
    await until(() => got.some((p) => p.type === 0x02 && p.stream === 9));
    expect(new TextDecoder().decode(got.find((p) => p.type === 0x02)!.payload)).toBe("re:dns?");
    relay.close();
    echo.close();
  });
});
