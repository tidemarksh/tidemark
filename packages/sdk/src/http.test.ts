import type { GuestConnection } from "@tidemarksh/machine";
import { describe, expect, it } from "vite-plus/test";

import { fetchOver, requestStream } from "./http.ts";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** A guest's server that answers `answer` (in pieces of `piece` bytes) and ends; what it was sent. */
function server(answer: string, piece = 7) {
  const sent: Uint8Array[] = [];
  let listener: (bytes: Uint8Array | null) => void = () => {};
  const conn: GuestConnection = {
    send: (bytes) => {
      sent.push(bytes);
      queueMicrotask(() => {
        const b = encoder.encode(answer);
        for (let at = 0; at < b.length; at += piece) listener(b.subarray(at, at + piece));
        listener(null);
      });
    },
    onData: (l) => {
      listener = l;
      return () => {};
    },
    close: () => {},
  };
  return { conn, request: () => decoder.decode(sent[0]) };
}

describe("fetchOver", () => {
  it("sends the request with its host and reads an answer with a length", async () => {
    const s = server("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello");
    const r = await fetchOver(s.conn, 3000, "/api?x=1");
    expect(s.request()).toMatch(/^GET \/api\?x=1 HTTP\/1\.1\r\n/);
    expect(s.request()).toContain("host: localhost:3000\r\n");
    expect(s.request()).toContain("connection: close\r\n");
    expect(r.status).toBe(200);
    expect(r.headers.get("content-type")).toBe("text/plain");
    expect(await r.text()).toBe("hello");
  });

  it("joins a chunked answer", async () => {
    const s = server(
      "HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n6;x=y\r\npedia!\r\n0\r\n\r\n",
      3,
    );
    const r = await fetchOver(s.conn, 80, "/");
    expect(r.status).toBe(201);
    expect(await r.text()).toBe("Wikipedia!");
  });

  it("reads to the end without a length, and sends a body with its length", async () => {
    const s = server("HTTP/1.0 404 Not Found\r\n\r\nno such page");
    const r = await fetchOver(s.conn, 80, "/x", { method: "POST", body: "a=1" });
    expect(s.request()).toContain("content-length: 3\r\n");
    expect(s.request().endsWith("\r\n\r\na=1")).toBe(true);
    expect(r.status).toBe(404);
    expect(await r.text()).toBe("no such page");
  });

  it("refuses what is not HTTP", async () => {
    const s = server("SSH-2.0-OpenSSH_9.6\r\n\r\n");
    await expect(fetchOver(s.conn, 22, "/")).rejects.toThrow(/not HTTP/);
  });

  it("gives up on a server that does not answer when its signal says, and closes the connection", async () => {
    let closed = false;
    const silent: GuestConnection = { send: () => {}, onData: () => () => {}, close: () => (closed = true) };
    await expect(fetchOver(silent, 8000, "/", { signal: AbortSignal.timeout(20) })).rejects.toThrow();
    expect(closed).toBe(true);
  });
});

/** The body of a streamed answer, read to its end. */
async function text(body: ReadableStream<Uint8Array> | null): Promise<string> {
  if (body === null) return "";
  return new Response(body).text();
}

describe("requestStream", () => {
  it("passes on a body by its length, and drops the headers of one connection", async () => {
    const s = server("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\nX-A: b\r\n\r\nhelloEXTRA", 3);
    const a = await requestStream(s.conn, 8000, {
      method: "GET",
      path: "/x?y=1",
      headers: [["accept", "*/*"]],
      body: null,
    });
    expect(a.status).toBe(200);
    expect(a.headers).toEqual([
      ["Content-Length", "5"],
      ["X-A", "b"],
    ]);
    expect(await text(a.body)).toBe("hello");
    expect(s.request()).toMatch(
      /^GET \/x\?y=1 HTTP\/1\.1\r\nhost: localhost:8000\r\nconnection: close\r\naccept: \*\/\*\r\n\r\n$/,
    );
  });

  it("joins a chunked body's chunks, split anywhere", async () => {
    const s = server(
      "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n6;x=y\r\npedia \r\nE\r\nin \r\n\r\nchunks.\r\n0\r\n\r\n",
      2,
    );
    const a = await requestStream(s.conn, 80, { method: "GET", path: "/", headers: [], body: null });
    expect(a.headers).toEqual([]);
    expect(await text(a.body)).toBe("Wikipedia in \r\n\r\nchunks.");
  });

  it("reads to the end without a length, sends a body with its length, and gives no body for 204", async () => {
    const s = server("HTTP/1.1 200 OK\r\n\r\nall of it");
    const a = await requestStream(s.conn, 80, {
      method: "POST",
      path: "/p",
      headers: [
        ["Host", "elsewhere"],
        ["Content-Length", "99"],
      ],
      body: new TextEncoder().encode("abc"),
    });
    expect(await text(a.body)).toBe("all of it");
    expect(s.request()).toContain("content-length: 3\r\n\r\nabc");
    expect(s.request()).not.toContain("elsewhere");
    const none = await requestStream(server("HTTP/1.1 204 No Content\r\n\r\n").conn, 80, {
      method: "DELETE",
      path: "/",
      headers: [],
      body: null,
    });
    expect(none.status).toBe(204);
    expect(none.body).toBeNull();
  });
});
