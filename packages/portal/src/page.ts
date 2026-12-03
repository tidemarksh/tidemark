// What a portal's page runs, the guest's pages and the portal's own: the connection to the machine's tab (an iframe of
// the machine's page's origin, the bridge, hands it), given to the Service Worker when it asks; and WebSocket to this
// origin made to go to the guest. The Service Worker puts this function into each HTML page of the guest, inline,
// before the page's own scripts (`pageMain.toString()`, called with the portal's name): it uses nothing from outside
// itself.

/** `name`: the portal's, as its address has it (config.ts, `portalName`). */
export function pageMain(name: string): void {
  const portalWindow = window as unknown as {
    __tidemarkPortal?: { connect(): Promise<MessagePort | null> };
    WebSocket: typeof WebSocket;
  };
  if (portalWindow.__tidemarkPortal !== undefined) return;

  // ---- the connection to the machine's tab, through the bridge
  const bridgeUrl = localStorage.getItem("tidemark-bridge");
  const bridgeOrigin = bridgeUrl === null ? "" : new URL(bridgeUrl).origin;
  let frame: HTMLIFrameElement | null = null;
  let ready: Promise<void> | null = null;
  let readied: () => void = () => {};
  let next = 0;
  const answers = new Map<number, (port: MessagePort | null) => void>();
  addEventListener("message", (event: MessageEvent<{ ready?: boolean; answer?: number; none?: boolean }>) => {
    if (event.origin !== bridgeOrigin || event.source !== frame?.contentWindow) return;
    if (event.data.ready) readied();
    if (event.data.answer !== undefined) {
      answers.get(event.data.answer)?.(event.data.none ? null : event.ports[0]);
      answers.delete(event.data.answer);
    }
  });
  const bridge = (): Promise<void> => {
    if (ready !== null) return ready;
    ready = new Promise<void>((resolve) => {
      readied = resolve;
      const place = () => {
        frame = document.createElement("iframe");
        const u = new URL(bridgeUrl!);
        u.searchParams.set("name", name);
        frame.src = u.href;
        frame.hidden = true;
        frame.setAttribute("aria-hidden", "true");
        (document.body ?? document.documentElement).append(frame);
      };
      if (document.body !== null || document.readyState !== "loading") place();
      else document.addEventListener("DOMContentLoaded", place, { once: true });
    });
    return ready;
  };
  /** A new connection to the machine's tab (null: the tab or the portal is gone). */
  const connect = async (): Promise<MessagePort | null> => {
    if (bridgeUrl === null) return null;
    await bridge();
    const id = next++;
    return new Promise((resolve) => {
      answers.set(id, resolve);
      frame!.contentWindow!.postMessage({ want: id }, bridgeOrigin);
      setTimeout(() => {
        if (answers.delete(id)) resolve(null);
      }, 10_000);
    });
  };
  portalWindow.__tidemarkPortal = { connect };

  // ---- the Service Worker asks for a connection when it has none (it was stopped, and lost the one it had)
  navigator.serviceWorker?.addEventListener("message", (event: MessageEvent<{ type?: string }>) => {
    if (event.data?.type !== "need-port") return;
    void connect().then((port) => {
      if (port !== null) navigator.serviceWorker.controller?.postMessage({ type: "port" }, [port]);
    });
  });

  // ---- WebSocket to this origin goes to the guest's server (a Service Worker does not see WebSocket)
  const Real = portalWindow.WebSocket;
  const decoder = new TextDecoder();
  class PortalSocket extends EventTarget {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;
    readonly CONNECTING = 0;
    readonly OPEN = 1;
    readonly CLOSING = 2;
    readonly CLOSED = 3;
    readyState = 0;
    protocol = "";
    extensions = "";
    bufferedAmount = 0;
    binaryType: BinaryType = "blob";
    readonly url: string;
    onopen: ((event: Event) => void) | null = null;
    onmessage: ((event: MessageEvent) => void) | null = null;
    onclose: ((event: CloseEvent) => void) | null = null;
    onerror: ((event: Event) => void) | null = null;
    private talk: MessagePort | null = null;

    constructor(url: string | URL, protocols?: string | string[]) {
      super();
      const u = new URL(url, location.href);
      this.url = u.href;
      if (u.host !== location.host) {
        // (another site's: the browser's own)
        return new Real(url, protocols) as unknown as PortalSocket;
      }
      const offered = protocols === undefined ? [] : Array.isArray(protocols) ? protocols : [protocols];
      void connect().then((port) => {
        if (port === null) {
          this.ended(1006, "the machine's tab is not reachable", true);
          return;
        }
        const channel = new MessageChannel();
        this.talk = channel.port1;
        channel.port1.onmessage = (event) => this.heard(event.data as Heard);
        port.postMessage({ type: "ws", path: u.pathname + u.search, protocols: offered }, [channel.port2]);
      });
    }

    private fire<E extends Event>(event: E, handler: ((event: E) => void) | null): void {
      handler?.call(this, event);
      this.dispatchEvent(event);
    }

    private ended(code: number, reason: string, error: boolean): void {
      if (this.readyState === 3) return;
      this.readyState = 3;
      if (error) this.fire(new Event("error"), this.onerror);
      this.fire(new CloseEvent("close", { code, reason, wasClean: !error }), this.onclose);
    }

    private heard(m: Heard): void {
      if (m.type === "open") {
        this.readyState = 1;
        this.protocol = m.protocol;
        this.fire(new Event("open"), this.onopen);
      } else if (m.type === "message") {
        const data = m.text
          ? decoder.decode(m.data)
          : this.binaryType === "arraybuffer"
            ? m.data.buffer.slice(m.data.byteOffset, m.data.byteOffset + m.data.byteLength)
            : new Blob([m.data as BlobPart]);
        this.fire(new MessageEvent("message", { data, origin: location.origin }), this.onmessage);
      } else if (m.type === "close") this.ended(m.code, m.reason, false);
      else this.ended(1006, m.message, true);
    }

    send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void {
      if (this.readyState === 0) throw new DOMException("the WebSocket is not open yet", "InvalidStateError");
      if (this.readyState !== 1 || this.talk === null) return;
      const talk = this.talk;
      if (typeof data === "string") talk.postMessage({ type: "send", data });
      else if (data instanceof Blob)
        void data.arrayBuffer().then((b) => talk.postMessage({ type: "send", data: new Uint8Array(b) }));
      else if (ArrayBuffer.isView(data))
        talk.postMessage({
          type: "send",
          data: new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength)),
        });
      else talk.postMessage({ type: "send", data: new Uint8Array((data as ArrayBuffer).slice(0)) });
    }

    close(code?: number, reason?: string): void {
      if (this.readyState >= 2) return;
      this.readyState = 2;
      this.talk?.postMessage({ type: "close", code });
      this.ended(code ?? 1000, reason ?? "", false);
    }
  }
  type Heard =
    | { type: "open"; protocol: string }
    | { type: "message"; data: Uint8Array; text: boolean }
    | { type: "close"; code: number; reason: string }
    | { type: "error"; message: string };
  portalWindow.WebSocket = PortalSocket as unknown as typeof WebSocket;
}
