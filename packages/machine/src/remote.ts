// A file of the storage that is a copy of one at a URL, filled as it is read: what a read needs and the copy lacks is
// fetched (HTTP ranges, synchronously: only a worker may) into the local file, and a file of one byte per piece says
// which pieces are there, so nothing is fetched twice. Read only: an image a disk is over.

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
