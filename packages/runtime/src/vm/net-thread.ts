// The machine's network thread (`design/network-ja.md`): a thread of the VM's module that never blocks, so that it
// hears the networks. Each network is a BroadcastChannel (`tidemark-net-<id>`) that every tab with a machine on it
// listens to: a frame put on it reaches every other tab, and each card takes the frames for its address (and the
// broadcasts and multicasts). One tab per network serves it (DHCP, DNS, the gateway, in the module's netstack),
// chosen with a Web Lock; the leases it lends are passed around, so that the next tab to serve gives the same
// addresses. The serving tab's page also keeps them in the store, for when no tab serves the network.

import type { NetworkStart, NicStart } from "./shared.ts";

/** The exports the network thread uses. */
interface NetExports {
  tm_alloc(len: number): number;
  tm_net_word(): number;
  tm_net_take(k: number, buf: number, cap: number): number;
  tm_net_give(k: number, ptr: number, len: number): void;
  tm_gateway_mac(id: number, len: number, out: number): void;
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

export async function runNetwork(
  x: NetExports,
  memory: WebAssembly.Memory,
  nics: NicStart[],
  networks: NetworkStart[],
  log: (text: string) => void,
  keep: (network: string, leases: Uint8Array) => void,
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
      const mac = new TextEncoder().encode(net.id);
      bytes(frameBuf, mac.length).set(mac);
      x.tm_gateway_mac(frameBuf, mac.length, leasesBuf);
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
