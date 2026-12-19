import { type Machine, connectWebSocket, openPortal } from "@tidemarksh/sdk";

import { portalSite } from "../portal-site.ts";
import { type EditorHost, HOST_NAME } from "./frame.ts";

/** Expose the current VM's Code OSS host bridge on `window` for `/editor.html` iframes. */
export function offerEditorHost(vm: Machine, serverPort: number, ensureServer: () => Promise<void>): () => void {
  const portals = new Map<number, string>();
  let cancelled = false;
  let readyPromise: Promise<void> | null = null;

  const isListening = async (): Promise<boolean> => {
    try {
      const r = await vm.port(serverPort).fetch("/version", { signal: AbortSignal.timeout(2500) });
      return r.status < 500;
    } catch {
      return false;
    }
  };

  const startAndWait = async (): Promise<void> => {
    try {
      if (await isListening()) return;
      if (cancelled) return;

      let started = false;
      for (let attempt = 0; attempt < 3 && !started && !cancelled; attempt++) {
        try {
          await ensureServer();
          started = true;
        } catch (err) {
          if (attempt === 2) throw err;
          await new Promise((resolve) => setTimeout(resolve, 600));
        }
      }

      const deadline = Date.now() + 90_000;
      let retriedStart = false;
      while (!cancelled && Date.now() < deadline) {
        if (await isListening()) return;
        if (!retriedStart && Date.now() > deadline - 60_000) {
          retriedStart = true;
          await ensureServer().catch(() => {});
        }
        await new Promise((resolve) => setTimeout(resolve, 400));
      }
      if (!cancelled) {
        throw new Error("Timed out waiting for Code OSS server on port 8000");
      }
    } catch (err) {
      // Allow subsequent opens / retries to try again cleanly.
      readyPromise = null;
      throw err;
    }
  };

  const host: EditorHost = {
    get ready() {
      if (!readyPromise) readyPromise = startAndWait();
      return readyPromise;
    },
    async socket(port, path, hostName) {
      const ws = await connectWebSocket(await vm.port(port).connect(), path, hostName);
      return {
        send: (bytes) => ws.send(new Uint8Array(bytes)),
        close: (code) => ws.close(code),
        onMessage: (listener) => ws.onMessage((data) => listener(data)),
        onClose: (listener) => ws.onClose(listener),
      };
    },
    portal(port) {
      let url = portals.get(port);
      if (url === undefined) {
        url = openPortal(vm, port, { site: portalSite }).url;
        portals.set(port, url);
      }
      return url;
    },
  };

  (window as unknown as Record<string, EditorHost | undefined>)[HOST_NAME] = host;
  return () => {
    cancelled = true;
    delete (window as unknown as Record<string, EditorHost | undefined>)[HOST_NAME];
  };
}
