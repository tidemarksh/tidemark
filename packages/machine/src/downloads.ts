// Downloads through the relay, for URLs whose servers do not let this page read them (CORS): the download thread
// (`download-worker.ts`) speaks Wisp to the relay and TLS and HTTP over it, so the relay sees where, not what.

import { type FileAt, opfs } from "./file.ts";
import { type UrlCheck, fileNameOf } from "./download.ts";
import type { RelaySettings } from "./relay.ts";
import type { ImageMeta, PlainImageKind, VmStore } from "./store.ts";
import type { DownloadReply, DownloadRequest } from "./download-worker.ts";

type Request = DownloadRequest extends infer R ? (R extends unknown ? Omit<R, "wasmUrl" | "relay"> : never) : never;

function runDownload(
  wasmUrl: string,
  relay: RelaySettings,
  request: Request,
  onProgress?: (bytes: number, total: number | undefined) => void,
): Promise<unknown> {
  const worker = new Worker(new URL("./download-worker.ts", import.meta.url), { type: "module" });
  return new Promise((resolve, reject) => {
    worker.onmessage = (event: MessageEvent<DownloadReply>) => {
      const reply = event.data;
      if ("progress" in reply) {
        onProgress?.(reply.progress, reply.total);
        return;
      }
      worker.terminate();
      if (reply.ok) resolve(reply.value);
      else reject(new Error(reply.error));
    };
    worker.onerror = (event) => {
      worker.terminate();
      reject(new Error(event.message));
    };
    worker.postMessage({ ...request, wasmUrl, relay } as DownloadRequest);
  });
}

/** Whether the relay answers (and takes the user name and password). */
export async function testRelay(wasmUrl: string, relay: RelaySettings): Promise<void> {
  await runDownload(wasmUrl, relay, { op: "test" });
}

/** The URL checked through the relay: whether its server answers with the file, and the file's size. */
export async function checkUrlThroughRelay(wasmUrl: string, relay: RelaySettings, url: string): Promise<UrlCheck> {
  try {
    const answer = (await runDownload(wasmUrl, relay, { op: "check", url })) as { size: number | null; url: string };
    return { ok: true, sizeBytes: answer.size ?? undefined, name: fileNameOf(url), via: "relay" };
  } catch (error) {
    return { ok: false, reason: "relay", message: error instanceof Error ? error.message : String(error) };
  }
}

/** An ISO, a boot file or a cloud image downloaded through the relay into the store. */
export function downloadThroughRelay(
  store: VmStore,
  wasmUrl: string,
  relay: RelaySettings,
  kind: PlainImageKind,
  url: string,
  onProgress?: (bytes: number, total: number | undefined) => void,
  name?: string,
): Promise<ImageMeta> {
  return store.addImage(kind, name ?? fileNameOf(url), { type: "url", url }, ({ path }) =>
    fetchThroughRelay(wasmUrl, relay, url, opfs(path.join("/")), onProgress),
  );
}

/** The file at `url`, downloaded through the relay to `at` (the relay needs no CORS of the server). Returns its size. */
export async function fetchThroughRelay(
  wasmUrl: string,
  relay: RelaySettings,
  url: string,
  at: FileAt,
  onProgress?: (bytes: number, total: number | undefined) => void,
): Promise<number> {
  return (await runDownload(wasmUrl, relay, { op: "download", url, at }, onProgress)) as number;
}
