// The relay inside a Node.js program: a WebSocket stand-in whose other end is a Wisp server (protocol.md v1) on this
// process's own sockets. A machine run from Node.js reaches the internet as a page does, through Wisp, without a
// relay to run beside it.

import { Socket } from "node:net";
import { createSocket, type Socket as UdpSocket } from "node:dgram";

const CONNECT = 0x01;
const DATA = 0x02;
const CONTINUE = 0x03;
const CLOSE = 0x04;
const TCP = 0x01;
const UDP = 0x02;
// close reasons
const VOLUNTARY = 0x02;
const NETWORK_ERROR = 0x03;
const UNREACHABLE = 0x42;
const REFUSED = 0x44;
/** The TCP DATA packets a client may send a stream before the server's next CONTINUE. */
const BUFFER = 128;

function packet(type: number, stream: number, payload: Uint8Array = new Uint8Array(0)): ArrayBuffer {
  const out = new Uint8Array(5 + payload.length);
  out[0] = type;
  new DataView(out.buffer).setUint32(1, stream, true);
  out.set(payload, 5);
  return out.buffer;
}

function u32(v: number): Uint8Array {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, v, true);
  return b;
}

type Stream =
  | { kind: "tcp"; socket: Socket; taken: number }
  | { kind: "udp"; socket: UdpSocket; host: string; port: number };

/** A WebSocket, as the network thread uses one (`binaryType` "arraybuffer", `send`, `close`, the four handlers),
 *  whose server is a Wisp server in this process. */
export class InProcessRelay {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  readyState = InProcessRelay.CONNECTING;
  binaryType = "arraybuffer";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: ArrayBuffer }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  private readonly streams = new Map<number, Stream>();

  constructor(_url?: string, _protocols?: string | string[]) {
    queueMicrotask(() => {
      this.readyState = InProcessRelay.OPEN;
      this.onopen?.({});
      // (a v1 server: every stream's credit at once)
      this.reply(packet(CONTINUE, 0, u32(BUFFER)));
    });
  }

  send(data: ArrayBuffer | Uint8Array): void {
    if (this.readyState !== InProcessRelay.OPEN) return;
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (bytes.length < 5) return;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
    const type = bytes[0];
    const id = view.getUint32(1, true);
    const payload = bytes.subarray(5);
    if (type === CONNECT && payload.length >= 3) {
      const port = new DataView(payload.buffer, payload.byteOffset).getUint16(1, true);
      const host = new TextDecoder().decode(payload.subarray(3));
      if (payload[0] === TCP) this.openTcp(id, host, port);
      else if (payload[0] === UDP) this.openUdp(id, host, port);
      else this.reply(packet(CLOSE, id, new Uint8Array([UNREACHABLE])));
    } else if (type === DATA) {
      const s = this.streams.get(id);
      if (s?.kind === "tcp") {
        s.socket.write(payload.slice(), () => {
          // (the client's credit is given back as the host's socket takes what it sent)
          if (++s.taken >= BUFFER / 2 && this.streams.get(id) === s) {
            this.reply(packet(CONTINUE, id, u32(BUFFER)));
            s.taken = 0;
          }
        });
      } else if (s?.kind === "udp") {
        s.socket.send(payload.slice(), s.port, s.host);
      }
    } else if (type === CLOSE) {
      this.drop(id);
    }
  }

  close(): void {
    if (this.readyState >= InProcessRelay.CLOSING) return;
    this.readyState = InProcessRelay.CLOSED;
    for (const id of Array.from(this.streams.keys())) this.drop(id);
    queueMicrotask(() => this.onclose?.({}));
  }

  private reply(data: ArrayBuffer): void {
    if (this.readyState === InProcessRelay.OPEN) this.onmessage?.({ data });
  }

  private openTcp(id: number, host: string, port: number): void {
    const socket = new Socket();
    const stream: Stream = { kind: "tcp", socket, taken: 0 };
    this.streams.set(id, stream);
    let connected = false;
    socket.on("connect", () => (connected = true));
    socket.on("data", (chunk: Buffer) => this.reply(packet(DATA, id, chunk)));
    socket.on("error", (e: NodeJS.ErrnoException) => {
      if (this.streams.get(id) !== stream) return;
      this.streams.delete(id);
      const reason = connected ? NETWORK_ERROR : e.code === "ECONNREFUSED" ? REFUSED : UNREACHABLE;
      this.reply(packet(CLOSE, id, new Uint8Array([reason])));
    });
    socket.on("close", () => {
      if (this.streams.get(id) !== stream) return;
      this.streams.delete(id);
      this.reply(packet(CLOSE, id, new Uint8Array([VOLUNTARY])));
    });
    socket.connect(port, host);
  }

  private openUdp(id: number, host: string, port: number): void {
    const socket = createSocket(host.includes(":") ? "udp6" : "udp4");
    this.streams.set(id, { kind: "udp", socket, host, port });
    socket.on("message", (msg: Buffer) => this.reply(packet(DATA, id, msg)));
    socket.on("error", () => {
      if (!this.streams.delete(id)) return;
      this.reply(packet(CLOSE, id, new Uint8Array([NETWORK_ERROR])));
      socket.close();
    });
  }

  private drop(id: number): void {
    const s = this.streams.get(id);
    if (!s) return;
    this.streams.delete(id);
    if (s.kind === "tcp") s.socket.destroy();
    else s.socket.close();
  }
}
