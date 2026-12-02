// Files at places of the file system (`@tidemarksh/machine`'s `openFile`, as the SDK's Node.js machines open them),
// and the copy of a file at a URL (`remoteHandle`).
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { afterEach, beforeEach, describe, expect, test } from "vite-plus/test";

import {
  FileInUseError,
  REMOTE_AHEAD,
  REMOTE_PIECE,
  type SyncAccessHandle,
  file,
  openFile,
  remoteHandle,
} from "@tidemarksh/machine";

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "tm-file-"));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

describe("openFile (the file system)", () => {
  test("makes a file and its directories, and reads and writes views of shared memory", async () => {
    const at = file(join(dir, "a/b/disk"));
    const f = await openFile(at, { create: true });
    const shared = new Uint8Array(new SharedArrayBuffer(16), 4, 8);
    shared.set([1, 2, 3, 4, 5, 6, 7, 8]);
    expect(f.write(shared, { at: 100 })).toBe(8);
    expect(f.getSize()).toBe(108);
    const back = new Uint8Array(new SharedArrayBuffer(8));
    expect(f.read(back, { at: 100 })).toBe(8);
    expect([...back]).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    f.close();
  });

  test("a file open for writing is not opened for writing again, until it is closed", async () => {
    const at = file(join(dir, "disk"));
    const f = await openFile(at, { create: true });
    await expect(openFile(at)).rejects.toBeInstanceOf(FileInUseError);
    // (reading only takes no lock: images that disks are over are shared)
    (await openFile(at, { readOnly: true })).close();
    f.close();
    (await openFile(at)).close();
  });

  test("the lock of a program that is gone is taken over", async () => {
    const path = join(dir, "disk");
    writeFileSync(path, "");
    // (no process has this id: Linux's ids stay below 2^22)
    writeFileSync(`${path}.lock`, String(2 ** 30));
    const f = await openFile(file(path));
    expect(readFileSync(`${path}.lock`, "utf8")).toBe(String(process.pid));
    f.close();
  });

  test("does not cut a file it makes that is there", async () => {
    const path = join(dir, "state");
    writeFileSync(path, "abcd");
    const f = await openFile(file(path), { create: true });
    expect(f.getSize()).toBe(4);
    f.close();
  });
});

describe("remoteHandle (a copy of a file at a URL)", () => {
  /** A server of one file (`body`), answering HEAD with `etag` and ranges, through a stand-in XMLHttpRequest. */
  function serve(body: Uint8Array, etag: string) {
    const fetched: string[] = [];
    class Xhr {
      method = "";
      range = "";
      status = 0;
      response: ArrayBuffer | null = null;
      responseType = "";
      open(method: string) {
        this.method = method;
      }
      setRequestHeader(_: string, value: string) {
        this.range = value;
      }
      getResponseHeader(name: string) {
        return name === "ETag" ? etag : null;
      }
      send() {
        if (this.method === "HEAD") {
          this.status = 200;
          return;
        }
        const [from, to] = /bytes=(\d+)-(\d+)/.exec(this.range)!.slice(1).map(Number);
        fetched.push(this.range);
        this.status = 206;
        this.response = body.slice(from, to + 1).buffer;
      }
    }
    (globalThis as unknown as { XMLHttpRequest: unknown }).XMLHttpRequest = Xhr;
    return fetched;
  }

  async function copy(): Promise<SyncAccessHandle> {
    const local = await openFile(file(join(dir, "copy")), { create: true });
    const marks = await openFile(file(join(dir, "copy.fetched")), { create: true });
    return remoteHandle(local, marks, "https://example.test/image", 2 * REMOTE_PIECE);
  }

  test("fetches a piece once, and keeps the image's identity with its marks", async () => {
    const body = new Uint8Array(2 * REMOTE_PIECE).map((_, k) => k % 251);
    const fetched = serve(body, '"v1"');
    let h = await copy();
    const into = new Uint8Array(16);
    h.read(into, { at: REMOTE_PIECE + 3 });
    expect([...into]).toEqual([...body.subarray(REMOTE_PIECE + 3, REMOTE_PIECE + 19)]);
    h.close();
    h = await copy();
    h.read(into, { at: REMOTE_PIECE + 3 });
    h.close();
    expect(fetched).toHaveLength(1);
  });

  test("fetches more at a time while the reads go on in order, and one piece after a jump", async () => {
    const n = 64;
    const body = new Uint8Array(n * REMOTE_PIECE).map((_, k) => (k * 7) % 253);
    const fetched = serve(body, '"v1"');
    const local = await openFile(file(join(dir, "seq")), { create: true });
    const marks = await openFile(file(join(dir, "seq.fetched")), { create: true });
    const h = remoteHandle(local, marks, "https://example.test/image", n * REMOTE_PIECE);
    const pieces = () =>
      fetched.map((r) => {
        const [from, to] = /bytes=(\d+)-(\d+)/.exec(r)!.slice(1).map(Number);
        return (to + 1 - from) / REMOTE_PIECE;
      });
    // (a reader that goes on in order, 64 KiB at a time, to the end)
    const into = new Uint8Array(64 * 1024);
    for (let at = 0; at < n * REMOTE_PIECE; at += into.length) {
      h.read(into, { at });
      expect(into[5]).toBe(body[at + 5]);
    }
    expect(pieces()).toEqual([1, 2, 4, 8, REMOTE_AHEAD, REMOTE_AHEAD, REMOTE_AHEAD, 1]);
    h.close();

    // (a jump: one piece, then growing again from there)
    fetched.length = 0;
    const local2 = await openFile(file(join(dir, "jump")), { create: true });
    const marks2 = await openFile(file(join(dir, "jump.fetched")), { create: true });
    const j = remoteHandle(local2, marks2, "https://example.test/image", n * REMOTE_PIECE);
    for (const piece of [0, 10, 11, 13]) j.read(into, { at: piece * REMOTE_PIECE });
    expect(fetched).toEqual(
      [
        [0, 0],
        [10, 10],
        [11, 12],
        [13, 16],
      ].map(([a, b]) => `bytes=${a * REMOTE_PIECE}-${(b + 1) * REMOTE_PIECE - 1}`),
    );
    j.close();
  });

  test("refuses a copy of a file that has changed at the URL", async () => {
    const body = new Uint8Array(2 * REMOTE_PIECE);
    serve(body, '"v1"');
    (await copy()).close();
    serve(body, '"v2"');
    await expect(copy()).rejects.toThrow(/is not the file its copy here was made from/);
  });
});
