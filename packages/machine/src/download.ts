// Whether this page can download a file from a URL. Until the relay exists, a server must allow web pages of other
// sites to read its files (CORS); many do not (Debian's and Ubuntu's own download servers; Fedora CoreOS's do), and the
// user is told so at once, with the way around it: download the file and drop it in.

export type UrlCheck =
  /** the file can be downloaded (`via` "relay": through the relay); its size when the server says */
  | { ok: true; sizeBytes: number | undefined; name: string; via?: "direct" | "relay" }
  /** the server answered, but not with the file */
  | { ok: false; reason: "status"; status: number }
  /** the browser did not let the page see an answer: the server does not allow it (CORS), or cannot be reached */
  | { ok: false; reason: "refused" }
  | { ok: false; reason: "invalid" }
  /** the relay could not get it (`message` says why) */
  | { ok: false; reason: "relay"; message: string };

/** The last part of a URL's path, without its query: the file's name. */
export function fileNameOf(url: string): string {
  try {
    const parts = new URL(url).pathname.split("/").filter((part) => part !== "");
    return decodeURIComponent(parts.at(-1) ?? "") || "download";
  } catch {
    return "download";
  }
}

/** Ask for the URL's first byte, as the download would (the answer's headers only). */
export async function checkUrl(url: string, signal?: AbortSignal): Promise<UrlCheck> {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return { ok: false, reason: "invalid" };
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return { ok: false, reason: "invalid" };
  const stop = new AbortController();
  signal?.addEventListener("abort", () => stop.abort());
  try {
    const response = await fetch(parsed, { headers: { Range: "bytes=0-0" }, signal: stop.signal });
    stop.abort();
    if (!response.ok) return { ok: false, reason: "status", status: response.status };
    const range = response.headers.get("content-range")?.match(/\/(\d+)$/);
    const length = Number(response.headers.get("content-length"));
    const sizeBytes = range ? Number(range[1]) : response.status === 200 && length > 0 ? length : undefined;
    return { ok: true, sizeBytes, name: fileNameOf(url) };
  } catch (error) {
    if (signal?.aborted) throw error;
    return { ok: false, reason: "refused" };
  }
}
