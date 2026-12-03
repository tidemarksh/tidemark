// The relay this browser uses (`tm-relay`, or any Wisp server): its WebSocket URL and, when it asks for them, a user
// name and password. Kept in this browser's localStorage, shared by the site's tabs; the password is kept as typed, so
// it should be one for the relay alone.

export interface RelaySettings {
  /** `ws://` or `wss://`, normally ending in `/` (Wisp's convention) */
  url: string;
  user: string;
  password: string;
}

const KEY = "tidemark.relay";

/** The relay used when none was chosen in this browser: the public site's (VITE_TIDEMARK_RELAY, `cargo xtask dist`). */
export const DEFAULT_RELAY: string | undefined = import.meta.env.VITE_TIDEMARK_RELAY;

export function readRelaySettings(): RelaySettings | null {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "null") as Partial<RelaySettings> | null;
    if (saved === null && DEFAULT_RELAY) return { url: DEFAULT_RELAY, user: "", password: "" };
    if (saved === null || typeof saved.url !== "string" || saved.url.trim() === "") return null;
    return { url: saved.url.trim(), user: saved.user ?? "", password: saved.password ?? "" };
  } catch {
    return null;
  }
}

export function writeRelaySettings(settings: RelaySettings | null): void {
  if (settings === null || settings.url.trim() === "") localStorage.removeItem(KEY);
  else localStorage.setItem(KEY, JSON.stringify({ ...settings, url: settings.url.trim() }));
}

/** Why the URL cannot be a relay's, if it cannot; a warning when what passes through it could be read on the way. */
export function checkRelayUrl(url: string): { error?: string; warning?: string } {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return { error: "Enter the relay's URL, such as ws://127.0.0.1:8765/." };
  }
  if (parsed.protocol !== "ws:" && parsed.protocol !== "wss:")
    return { error: "A relay's URL starts with ws:// or wss://." };
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(parsed.hostname);
  if (parsed.protocol === "ws:" && !local) {
    return {
      warning: "Without TLS (ws://), anyone on the way to the relay can read and change what passes. Use wss://.",
    };
  }
  return {};
}
