// A file of the storage that is a copy of one at a URL, filled as it is read: what a read needs and the copy lacks is
// fetched (HTTP ranges, synchronously: only a worker may) into the local file, and a file of one byte per piece says
// which pieces are there, so nothing is fetched twice. Read only: an image a disk is over.
//
// After the piece marks, that file holds what the server said of the file when the copy was begun (its ETag,
// Last-Modified and size): a file at the URL that is not that one any more (made again, a new version) is refused,
// for its pieces and the copy's would make a disk over it read a file system that is neither.

import type { SyncAccessHandle } from "./storage.ts";

/** The pieces a remote file is fetched in. */
export const REMOTE_PIECE = 256 * 1024;

/** The copy of the file at `url` (`size` bytes) in `local`, the pieces it holds marked in `fetched`. */
export function remoteHandle(
  local: SyncAccessHandle,
  fetched: SyncAccessHandle,
  url: string,
  size: number,
): SyncAccessHandle {
  const pieces = Math.ceil(size / REMOTE_PIECE);
  const have = new Uint8Array(pieces);
  fetched.read(have, { at: 0 });
  checkSame(fetched, pieces, url, size);
  /** Fetch pieces `first` to `last` (in one request) into the copy. */
  const fetchPieces = (first: number, last: number) => {
    const from = first * REMOTE_PIECE;
    const to = Math.min(size, (last + 1) * REMOTE_PIECE) - 1;
    const xhr = new XMLHttpRequest();
    xhr.open("GET", url, false);
    xhr.responseType = "arraybuffer";
    xhr.setRequestHeader("Range", `bytes=${from}-${to}`);
    xhr.send();
    const data = new Uint8Array(xhr.response as ArrayBuffer);
    if (xhr.status !== 206 || data.length !== to - from + 1) {
      throw new Error(`${url}: bytes ${from}-${to} came as ${xhr.status} with ${data.length} bytes`);
    }
    local.write(data, { at: from });
    have.fill(1, first, last + 1);
    fetched.write(have.subarray(first, last + 1), { at: first });
  };
  return {
    read(buffer, options) {
      const at = options?.at ?? 0;
      const end = Math.min(size, at + buffer.byteLength);
      // (each run of pieces the copy lacks, in one request)
      let run = -1;
      for (let p = Math.floor(at / REMOTE_PIECE); p <= Math.floor((end - 1) / REMOTE_PIECE) + 1; p++) {
        const missing = p * REMOTE_PIECE < end && have[p] === 0;
        if (missing && run < 0) run = p;
        if (!missing && run >= 0) {
          fetchPieces(run, p - 1);
          run = -1;
        }
      }
      return end > at ? local.read(new Uint8Array(buffer.buffer, buffer.byteOffset, end - at), { at }) : 0;
    },
    write() {
      throw new Error(`${url} is read only`);
    },
    getSize: () => size,
    truncate() {
      throw new Error(`${url} is read only`);
    },
    flush() {
      local.flush();
      fetched.flush();
    },
    close() {
      local.close();
      fetched.close();
    },
  };
}

/** What the server says of the file at `url` (ETag, Last-Modified, size), as one line. */
function identity(url: string, size: number): string {
  const xhr = new XMLHttpRequest();
  xhr.open("HEAD", url, false);
  xhr.send();
  if (xhr.status < 200 || xhr.status >= 300) throw new Error(`${url}: HEAD came as ${xhr.status}`);
  // (a server of another origin shows its ETag only if it exposes it; Last-Modified it always may)
  return JSON.stringify([xhr.getResponseHeader("ETag") ?? "", xhr.getResponseHeader("Last-Modified") ?? "", size]);
}

/**
 * The file at `url` is the one the copy was begun from (the marks file's tail says which), else an error: the copy
 * and the disks over it belong to another file. A copy that says nothing yet (a new one, or one made before this was
 * kept) is marked now.
 */
function checkSame(fetched: SyncAccessHandle, pieces: number, url: string, size: number) {
  const now = identity(url, size);
  const tail = fetched.getSize() - pieces;
  if (tail > 0) {
    const kept = new Uint8Array(tail);
    fetched.read(kept, { at: pieces });
    const then = new TextDecoder().decode(kept);
    const [etag, modified, bytes] = JSON.parse(then) as [string, string, number];
    const [etagNow, modifiedNow] = JSON.parse(now) as [string, string, number];
    // (the ETags say when both are known, else the times; the size always)
    const same =
      bytes === size &&
      (etag !== "" && etagNow !== ""
        ? etag === etagNow
        : modified === "" || modifiedNow === "" || modified === modifiedNow);
    if (!same) {
      throw new Error(
        `${url} is not the file its copy here was made from (then ${then}, now ${now}): the disks over it cannot be used`,
      );
    }
    return;
  }
  const line = new TextEncoder().encode(now);
  fetched.truncate(pieces);
  fetched.write(line, { at: pieces });
  fetched.flush();
}
