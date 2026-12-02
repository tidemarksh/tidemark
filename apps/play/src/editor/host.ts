// What the editor (editor.html, a frame of the demos' page) asks of the page, which has the machine: that the editor's
// server answers, a WebSocket to a port of the guest, and a portal for a port. The frame is a realm of its own: what
// crosses is copied into the receiving side's own arrays.

import { type Machine, connectWebSocket, openPortal } from "@tidemarksh/sdk";

import { portalSite } from "../portal-site.ts";
import { type EditorHost, HOST_NAME } from "./frame.ts";

/** Offer the editor, whose server is the guest's `serverPort`, what it asks of `vm`. */
export function offerEditorHost(vm: Machine, serverPort: number): void {
  const portals = new Map<number, string>();
  const ready = (async () => {
    // (its port answers once the guest goes on and the server listens)
    for (;;) {
      try {
        // (a try that is not answered in 3 s is given up: the guest may not be reachable yet)
        if ((await vm.port(serverPort).fetch("/version", { signal: AbortSignal.timeout(3000) })).status < 500) return;
      } catch {
        // not yet
      }
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  })();
  const host: EditorHost = {
    ready,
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
        url = openPortal(vm, port, portalSite === undefined ? {} : { site: portalSite }).url;
        portals.set(port, url);
      }
      return url;
    },
  };
  (window as unknown as Record<string, EditorHost>)[HOST_NAME] = host;
}
