// The page's TCP connections and UDP exchanges with a guest's ports (the portal's way to the guest's servers), over the
// MessagePort the machine's network thread holds the other end of (`@tidemarksh/net`'s `PortalRequest` and
// `PortalEvent`).

import type { PortalEvent, PortalRequest } from "@tidemarksh/net";

/** A TCP connection the page opened to a port of the guest. */
export interface GuestConnection {
  send(bytes: Uint8Array): void;
  /** what the guest sends, and null at its end */
  onData(listener: (bytes: Uint8Array | null) => void): () => void;
  /** end the page's side */
  close(): void;
}

/** UDP datagrams the page exchanges with a port of the guest, from a port of the machine's gateway's own address. A
 *  datagram is of at most 1472 bytes (what a frame of the guest's network carries); one may be lost, as any. */
export interface GuestDatagrams {
  /** one datagram to the guest's port */
  send(datagram: Uint8Array): void;
  /** each datagram the guest's port sends back, and null at the exchange's end (2 minutes with none either way) */
  onData(listener: (datagram: Uint8Array | null) => void): () => void;
  /** end the exchange */
  close(): void;
}

export class Portal {
  private nextReq = 1;
  private readonly opening = new Map<number, (conn: number) => void>();
  private readonly listeners = new Map<number, Set<(bytes: Uint8Array | null) => void>>();
  /** what came on a connection before anyone listened */
  private readonly early = new Map<number, (Uint8Array | null)[]>();

  constructor(private readonly port: MessagePort) {
    port.onmessage = ({ data: m }: MessageEvent<PortalEvent>) => {
      if (m.op === "opened") {
        this.opening.get(m.req)?.(m.conn);
        this.opening.delete(m.req);
        return;
      }
      const piece = m.op === "data" ? m.data : null;
      const ls = this.listeners.get(m.conn);
      if (ls === undefined || ls.size === 0) {
        const kept = this.early.get(m.conn) ?? [];
        kept.push(piece);
        this.early.set(m.conn, kept);
      } else for (const l of ls) l(piece);
    };
  }

  /** Connect to the guest's TCP `port`. */
  connect(port: number): Promise<GuestConnection> {
    return this.open(port, false);
  }

  /** Exchange datagrams with the guest's UDP `port`. */
  connectUdp(port: number): Promise<GuestDatagrams> {
    return this.open(port, true);
  }

  private open(port: number, udp: boolean): Promise<GuestConnection> {
    const req = this.nextReq++;
    return new Promise((resolve, reject) => {
      this.opening.set(req, (conn) => {
        if (conn < 0) {
          reject(
            new Error(
              "the guest cannot be reached: its machine has no network card that goes out, or it has sent nothing yet",
            ),
          );
          return;
        }
        this.listeners.set(conn, new Set());
        resolve({
          send: (bytes) => this.post({ op: "send", conn, data: bytes.slice() }),
          onData: (listener) => {
            this.listeners.get(conn)?.add(listener);
            for (const piece of this.early.get(conn) ?? []) listener(piece);
            this.early.delete(conn);
            return () => this.listeners.get(conn)?.delete(listener);
          },
          close: () => {
            this.post({ op: "close", conn });
            this.listeners.delete(conn);
            this.early.delete(conn);
          },
        });
      });
      this.post({ op: "open", req, port, udp });
    });
  }

  private post(m: PortalRequest): void {
    if (m.op === "send") this.port.postMessage(m, [m.data.buffer]);
    else this.port.postMessage(m);
  }
}
