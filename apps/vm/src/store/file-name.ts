/** The name a URL's file goes by: its path's last part (decoded), or "download". */
export function fileNameOf(url: string): string {
  try {
    const parts = new URL(url).pathname.split("/").filter((part) => part !== "");
    return decodeURIComponent(parts.at(-1) ?? "") || "download";
  } catch {
    return "download";
  }
}
