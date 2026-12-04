// A machine's network thread, for the PC and light machines (the PC machine's VM module and the light machine's
// devices' module export the same functions: crates/io/net-host): a thread of the module that never blocks, so that it
// hears the networks. Each network is a BroadcastChannel (`tidemark-net-<id>`) that every tab with a machine on it
// listens to: a frame put on it reaches every other tab, and each card takes the frames for its address (and the
// broadcasts and multicasts). One tab per network serves it (DHCP, DNS, the gateway, in the module's netstack),
// chosen with a Web Lock; the leases it lends are passed around, so that the next tab to serve gives the same
// addresses. The serving tab's page also keeps them in the store, for when no tab serves the network.
//
// A card on a network that goes out to the internet gets a gateway in this tab (in the module): the guest's
// connections to outside addresses end there and go over one WebSocket to the relay (Wisp), which this thread opens,
// and reopens when it closes.

/** A machine's card: its MAC address, and the network it is plugged into. */
export interface NicStart {
  mac: string;
  network: string;
}

/** A network the machine's cards are plugged into: its subnet (the network address as a number, the prefix), and
 *  whether Tidemark serves it (DHCP, DNS, the gateway). */
export interface NetworkStart {
  id: string;
  base: number;
  prefix: number;
  services: boolean;
  /** out to the internet through the relay */
  internet: boolean;
  /** the leases kept from when a tab last served it */
  leases: Uint8Array;
}

/** The machine's connection to the relay, as its page shows it. */
export type RelayLink =
  /** no relay is set in this browser */
  | { state: "unset" }
  | { state: "connecting" }
  | { state: "connected"; version: number }
  /** the relay refused the session (`reason` in words) */
  | { state: "refused"; reason: string }
  /** the connection closed or could not be made; it is tried again */
  | { state: "lost" };

// (for another product's module with the same exports: packages/user)

/** The exports the network thread uses. */
interface NetExports {
  tm_alloc(len: number): number;
  tm_net_word(): number;
  tm_net_take(k: number, buf: number, cap: number): number;
  tm_net_give(k: number, ptr: number, len: number): void;
  tm_gateway_mac(base: number, prefix: number, out: number): void;
  tm_services_start(
    net: number,
    base: number,
    prefix: number,
    mac: number,
    leases: number,
    len: number,
    now: number,
  ): void;
  tm_services_input(net: number, ptr: number, len: number, now: number): void;
  tm_services_poll(net: number, now: number): void;
  tm_services_take(net: number, buf: number, cap: number): number;
  tm_services_leases(net: number, buf: number, cap: number): number;
  tm_gw_start(
    k: number,
    base: number,
    prefix: number,
    gateway: number,
    mac: number,
    user: number,
    userLen: number,
    password: number,
    passwordLen: number,
    now: number,
  ): void;
  tm_gw_frame(k: number, ptr: number, len: number, now: number): number;
  tm_gw_pump(now: number): void;
  tm_relay_open(): void;
  tm_relay_closed(): void;
  tm_relay_message(ptr: number, len: number, now: number): void;
  tm_relay_take(buf: number, cap: number): number;
  tm_relay_status(): number;
  tm_portal_open(k: number, port: number, now: number): number;
  tm_portal_open_udp(k: number, port: number, now: number): number;
  tm_portal_send(conn: number, ptr: number, len: number, now: number): void;
  tm_portal_close(conn: number, now: number): void;
  tm_portal_take(buf: number, cap: number): number;
  tm_relay_reason(code: number, buf: number, cap: number): number;
}

/** The relay this browser uses. */
interface Relay {
  url: string;
  user: string;
  password: string;
}

/** What goes on a network's channel. */
type NetMessage =
  /** a frame */
  | { frame: ArrayBuffer }
  /** the leases of the tab that serves the network */
  | { leases: ArrayBuffer }
  /** a tab joined: the serving tab answers with its leases */
  | { hello: true };

const FRAME_ROOM = 2048;
/** The largest message to the relay: a DATA packet of the largest payload the Wisp client makes, and its header. */
const RELAY_ROOM = 64 << 10;
/** How often the gateways' TCP timers are let run. */
const GATEWAY_TICK_MS = 20;
/** Waits before reconnecting to the relay: doubled after each failure, up to the last. */
const RECONNECT_MS = [1000, 2000, 4000, 8000, 16000, 30000];
const LEASES_ROOM = 64 << 10;
/** How often the serving tab lets the services do what is due, and says its leases again. */
const SERVICES_TICK_MS = 1000;
const LEASES_AGAIN_MS = 30_000;

const macBytes = (mac: string) => Uint8Array.from(mac.split(":").map((byte) => Number.parseInt(byte, 16)));

/** The card at `mac` takes the frame: addressed to it, or to everyone (broadcast) or a group (multicast). */
function takes(mac: Uint8Array, frame: Uint8Array): boolean {
  if (frame.length < 14) return false;
  if ((frame[0] & 1) !== 0) return true;
  for (let k = 0; k < 6; k++) if (frame[k] !== mac[k]) return false;
  return true;
}

/** Sends what waits for the relay (set once the relay's connection exists). */
let relayFlush: () => void = () => {};
/** What came for the page's portal connections, posted to it. */
let portalFlush: () => void = () => {};

/** The page's connections to the guest's TCP ports (the portal), on a MessagePort between the page and the network
 *  thread: the page asks to open one (`req` names the asking), sends on it and ends it; the thread says which
 *  connection it opened (-1: none: the machine has no card going out, or its guest has sent nothing yet), and passes
 *  on what the guest sends and its end. One opened with `udp` exchanges datagrams with the guest's UDP port: each
 *  `send` is one datagram, and each `data` one. */
export type PortalRequest =
  | { op: "open"; req: number; port: number; udp?: boolean }
  | { op: "send"; conn: number; data: Uint8Array }
  | { op: "close"; conn: number };
export type PortalEvent =
  | { op: "opened"; req: number; conn: number }
  | { op: "data"; conn: number; data: Uint8Array }
  | { op: "end"; conn: number };

/** Room for one piece of a portal connection's data. */
const PORTAL_ROOM = 64 * 1024;

export async function runNetwork(
  x: NetExports,
  memory: WebAssembly.Memory,
  nics: NicStart[],
  networks: NetworkStart[],
  relay: Relay | null,
  log: (text: string) => void,
  keep: (network: string, leases: Uint8Array) => void,
  linked: (link: RelayLink) => void,
  portal: MessagePort | null,
): Promise<never> {
  const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr >>> 0, len);
  const frameBuf = x.tm_alloc(FRAME_ROOM) >>> 0;
  const leasesBuf = x.tm_alloc(LEASES_ROOM) >>> 0;
  const word = (x.tm_net_word() >>> 0) / 4;
  const cards = nics.map((nic, k) => ({ k, mac: macBytes(nic.mac), network: nic.network }));

  const nets = networks.map((network, index) => ({
    ...network,
    index,
    channel: new BroadcastChannel(`tidemark-net-${network.id}`),
    serving: false,
  }));
  type Net = (typeof nets)[number];
  const netOf = (id: string) => nets.find((net) => net.id === id)!;

  /** Give the frame to this tab's cards on the network (but the one it came from). */
  const giveCards = (net: Net, frame: Uint8Array, from: number) => {
    for (const card of cards) {
      if (card.network !== net.id || card.k === from || !takes(card.mac, frame)) continue;
      bytes(frameBuf, frame.length).set(frame);
      x.tm_net_give(card.k, frameBuf, frame.length);
    }
  };

  /** What the services sent: to the network and to this tab's cards; their leases, when they changed. */
  const drainServices = (net: Net) => {
    for (;;) {
      const n = x.tm_services_take(net.index, frameBuf, FRAME_ROOM);
      if (n < 0) break;
      if (n === 0) continue;
      const frame = bytes(frameBuf, n).slice();
      net.channel.postMessage({ frame: frame.buffer } satisfies NetMessage);
      giveCards(net, frame, -1);
    }
    const n = x.tm_services_leases(net.index, leasesBuf, LEASES_ROOM);
    if (n >= 0) {
      net.leases = bytes(leasesBuf, n).slice();
      net.channel.postMessage({ leases: net.leases.slice().buffer } satisfies NetMessage);
      keep(net.id, net.leases.slice());
    }
  };

  const toServices = (net: Net, frame: Uint8Array) => {
    if (!net.serving) return;
    bytes(frameBuf, frame.length).set(frame);
    x.tm_services_input(net.index, frameBuf, frame.length, Date.now());
    drainServices(net);
  };

  for (const net of nets) {
    net.channel.onmessage = (event: MessageEvent<NetMessage>) => {
      const message = event.data;
      if ("frame" in message) {
        const frame = new Uint8Array(message.frame);
        giveCards(net, frame, -1);
        toServices(net, frame);
      } else if ("leases" in message) {
        if (!net.serving) net.leases = new Uint8Array(message.leases);
      } else if (net.serving) {
        net.channel.postMessage({ leases: net.leases.slice().buffer } satisfies NetMessage);
      }
    };
    net.channel.postMessage({ hello: true } satisfies NetMessage);
    if (!net.services) continue;
    // One tab serves the network; this one waits its turn (and takes over when the serving tab goes).
    void navigator.locks.request(`tidemark-net-${net.id}-services`, async () => {
      x.tm_gateway_mac(net.base, net.prefix, leasesBuf);
      const gateway = bytes(leasesBuf, 6).slice();
      bytes(frameBuf, 6).set(gateway);
      bytes(leasesBuf, net.leases.length).set(net.leases);
      x.tm_services_start(net.index, net.base, net.prefix, frameBuf, leasesBuf, net.leases.length, Date.now());
      net.serving = true;
      let said = Date.now();
      for (;;) {
        await new Promise((resolve) => setTimeout(resolve, SERVICES_TICK_MS));
        x.tm_services_poll(net.index, Date.now());
        drainServices(net);
        if (Date.now() - said > LEASES_AGAIN_MS) {
          said = Date.now();
          net.channel.postMessage({ leases: net.leases.slice().buffer } satisfies NetMessage);
        }
      }
    });
  }
  log(`network: ${cards.length} card(s) on ${nets.map((net) => net.id.slice(0, 8)).join(", ")}`);

  // Gateways: one for each card on a network that goes out to the internet (through the relay's connection), and,
  // for the page's connections to the guest (the portal), one for the first card when none goes out: the guest's
  // ports are reached through a card's gateway, and a machine with no way out has its ports all the same.
  const outward = cards.filter((card) => netOf(card.network).internet);
  if (outward.length > 0 && relay === null) {
    log("internet: no relay is set (Network page), so the guests cannot reach the internet");
    linked({ state: "unset" });
  }
  const gatewayed = relay !== null && outward.length > 0 ? outward : portal !== null ? cards.slice(0, 1) : [];
  const gateways = new Set<number>();
  if (gatewayed.length > 0) {
    const text = new TextEncoder();
    const user = text.encode(relay?.user ?? "");
    const password = text.encode(relay?.password ?? "");
    const strings = x.tm_alloc(user.length + password.length + 1) >>> 0;
    bytes(strings, user.length).set(user);
    bytes(strings + user.length, password.length).set(password);
    for (const card of gatewayed) {
      const net = netOf(card.network);
      x.tm_gateway_mac(net.base, net.prefix, leasesBuf);
      bytes(leasesBuf + 6, 6).set(card.mac);
      x.tm_gw_start(
        card.k,
        net.base,
        net.prefix,
        leasesBuf,
        leasesBuf + 6,
        strings,
        user.length,
        strings + user.length,
        password.length,
        Date.now(),
      );
      gateways.add(card.k);
    }
  }
  if (relay !== null && outward.length > 0) {
    const relayBuf = x.tm_alloc(RELAY_ROOM) >>> 0;
    // (a larger message from another relay: a larger buffer, kept for the next one)
    let inBuf = relayBuf;
    let inRoom = RELAY_ROOM;
    let socket: WebSocket | undefined;
    let failures = 0;
    // the link as last told, so a change is told once
    let told = "";
    const tell = (link: RelayLink) => {
      const said = JSON.stringify(link);
      if (said === told) return;
      told = said;
      linked(link);
    };
    /** The Wisp session's state in the module, told when it changed. */
    const session = () => {
      const status = x.tm_relay_status();
      if (status >>> 8 === 1) tell({ state: "connected", version: status & 0xff });
      else if (status >>> 8 === 2) {
        const n = x.tm_relay_reason(status & 0xff, relayBuf, 256);
        tell({ state: "refused", reason: new TextDecoder().decode(bytes(relayBuf, n).slice()) });
      }
    };
    const flush = () => {
      if (socket?.readyState !== WebSocket.OPEN) return;
      for (;;) {
        const n = x.tm_relay_take(relayBuf, RELAY_ROOM);
        if (n < 0) break;
        if (n > 0) socket.send(bytes(relayBuf, n).slice());
      }
    };
    const connect = () => {
      if (!told.includes("refused")) tell({ state: "connecting" });
      const ws = new WebSocket(relay.url, ["wisp-v2"]);
      ws.binaryType = "arraybuffer";
      socket = ws;
      ws.onopen = () => {
        failures = 0;
        x.tm_relay_open();
        x.tm_gw_pump(Date.now());
        flush();
      };
      ws.onmessage = (event: MessageEvent<ArrayBuffer>) => {
        const data = new Uint8Array(event.data);
        if (data.length > inRoom) {
          inRoom = data.length;
          inBuf = x.tm_alloc(inRoom) >>> 0;
        }
        bytes(inBuf, data.length).set(data);
        x.tm_relay_message(inBuf, data.length, Date.now());
        flush();
        session();
      };
      ws.onclose = () => {
        session();
        x.tm_relay_closed();
        // (a refusal stays what is shown while it is tried again: it is the reason)
        if (!told.includes("refused")) tell({ state: "lost" });
        const wait = RECONNECT_MS[Math.min(failures, RECONNECT_MS.length - 1)];
        if (failures === 0) log(`internet: the relay's connection closed; trying again in ${wait / 1000} s`);
        failures++;
        setTimeout(connect, wait);
      };
    };
    connect();
    log(`internet: ${outward.length} card(s) go out through the relay at ${relay.url}`);
    relayFlush = flush;
  }
  if (gatewayed.length > 0) {
    setInterval(() => {
      x.tm_gw_pump(Date.now());
      relayFlush();
      portalFlush();
    }, GATEWAY_TICK_MS);

    // The portal: the page's connections to the guest behind the first card with a gateway.
    if (portal !== null) {
      const card = gatewayed[0].k;
      const portalBuf = x.tm_alloc(PORTAL_ROOM) >>> 0;
      // (the connections that exchange datagrams: what the page sends on one goes whole, as one datagram)
      const datagrams = new Set<number>();
      portalFlush = () => {
        for (;;) {
          const n = x.tm_portal_take(portalBuf, PORTAL_ROOM);
          if (n < 0) break;
          const piece = bytes(portalBuf, n).slice();
          const conn = new DataView(piece.buffer).getUint32(0, true);
          if (piece[4] === 1) {
            const data = piece.slice(5);
            portal.postMessage({ op: "data", conn, data } satisfies PortalEvent, [data.buffer]);
          } else portal.postMessage({ op: "end", conn } satisfies PortalEvent);
        }
      };
      portal.onmessage = ({ data: m }: MessageEvent<PortalRequest>) => {
        if (m.op === "open") {
          const conn = m.udp
            ? x.tm_portal_open_udp(card, m.port, Date.now())
            : x.tm_portal_open(card, m.port, Date.now());
          if (m.udp && conn >= 0) datagrams.add(conn);
          portal.postMessage({ op: "opened", req: m.req, conn } satisfies PortalEvent);
        } else if (m.op === "send") {
          if (datagrams.has(m.conn)) {
            // (whole, or not at all: one larger than the room, far larger than the guest's network's frames carry,
            // is lost, as a datagram may be)
            if (m.data.length <= PORTAL_ROOM) {
              bytes(portalBuf, m.data.length).set(m.data);
              x.tm_portal_send(m.conn, portalBuf, m.data.length, Date.now());
            }
          } else {
            for (let at = 0; at < m.data.length; at += PORTAL_ROOM) {
              const piece = m.data.subarray(at, at + PORTAL_ROOM);
              bytes(portalBuf, piece.length).set(piece);
              x.tm_portal_send(m.conn, portalBuf, piece.length, Date.now());
            }
          }
        } else {
          datagrams.delete(m.conn);
          x.tm_portal_close(m.conn, Date.now());
        }
        relayFlush();
        portalFlush();
      };
    }
  }

  // What the cards send: to the network, to this tab's other cards on it, and to the services if this tab serves it.
  type WaitAsync = (
    array: Int32Array,
    index: number,
    value: number,
    timeout: number,
  ) => { async: boolean; value: Promise<unknown> | string };
  const waitAsync = (Atomics as unknown as { waitAsync?: WaitAsync }).waitAsync;
  for (;;) {
    const words = new Int32Array(memory.buffer);
    const seen = Atomics.load(words, word);
    for (const card of cards) {
      for (;;) {
        const n = x.tm_net_take(card.k, frameBuf, FRAME_ROOM);
        if (n < 0) break;
        if (n === 0) continue;
        // (what goes out to the internet is the card's gateway's, not the network's)
        if (gateways.has(card.k) && x.tm_gw_frame(card.k, frameBuf, n, Date.now()) === 1) {
          relayFlush();
          portalFlush();
          continue;
        }
        const frame = bytes(frameBuf, n).slice();
        const net = netOf(card.network);
        net.channel.postMessage({ frame: frame.buffer } satisfies NetMessage);
        giveCards(net, frame, card.k);
        toServices(net, frame);
      }
    }
    if (waitAsync !== undefined) {
      const wait = waitAsync(words, word, seen, 1000);
      if (wait.async) await wait.value;
    } else {
      // (a browser without Atomics.waitAsync: a look every few milliseconds)
      await new Promise((resolve) => setTimeout(resolve, 2));
    }
  }
}
