// The screen's thread: the user's keys, pointer and wheel from the page's ring go to the devices' module (the virtio
// keyboard and tablet), and as often as the page draws, the module looks at the screen (the size the page would like,
// what the GPU worker did) and publishes its words for the page's draw loop, as the system product's device thread
// does for its machine. It also carries the guest agent's bytes (the port `org.qemu.guest_agent.0`) both ways, so it
// runs whether the machine has a screen or not.
import { EngineThread } from "@tidemarksh/engine";
import { agentTake } from "@tidemarksh/machine";
import { devicesInstance } from "./devices.ts";
import { EVENT_KEY, EVENT_POINTER, EVENT_WHEEL, INPUT_EVENTS as E, type ScreenStart } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
const log = (text: string) => port.post({ kind: "log", text });
port.listen((m) => {
  if ((m as ScreenStart).kind === "start") serve(m as ScreenStart);
});

/** How often the screen is looked at without an event (ms): the page draws about as often. */
const LOOK_MS = 16;

function serve(s: ScreenStart) {
  const engine = new EngineThread(s.engine.module, s.engineMemory, s.guest, s.engine.shared, s.engineRoom, [], log);
  const instance = devicesInstance(s.devices, s.guest, engine.exports, s.devicesRoom, [], log);
  const dx = instance.exports;
  if (s.screen) port.post({ kind: "screen", at: dx.tm_u_display() >>> 0 });
  const ring = new Int32Array(s.events);
  const AGENT_ROOM = 64 * 1024;
  const agentBuf = dx.tm_alloc(AGENT_ROOM) >>> 0;
  const agentBytes = () => new Uint8Array(s.devices.memory.buffer, agentBuf, AGENT_ROOM);
  for (;;) {
    // the guest agent: what the page sent, in; what it wrote, out
    // (as much as the port takes: what it does not take stays in the ring)
    const room = Math.min(dx.tm_u_agent_room(), AGENT_ROOM);
    const n = room > 0 ? agentTake(s.agent, agentBytes().subarray(0, room)) : 0;
    if (n > 0) dx.tm_u_agent_send(agentBuf, n);
    for (let m = dx.tm_u_agent_take(agentBuf, AGENT_ROOM); m > 0; m = dx.tm_u_agent_take(agentBuf, AGENT_ROOM)) {
      port.post({ kind: "agent", bytes: agentBytes().slice(0, m) });
    }
    const written = Atomics.load(ring, E.WRITE);
    for (let r = Atomics.load(ring, E.READ); r !== written; r = (r + 1) | 0) {
      const e = E.FIRST + (r & (E.COUNT - 1)) * E.SIZE;
      if (ring[e] === EVENT_KEY) dx.tm_u_key(ring[e + 1], ring[e + 2]);
      else if (ring[e] === EVENT_POINTER) dx.tm_u_pointer(ring[e + 1], ring[e + 2], ring[e + 3]);
      else if (ring[e] === EVENT_WHEEL) dx.tm_u_wheel(ring[e + 1]);
    }
    Atomics.store(ring, E.READ, written);
    if (s.screen) dx.tm_u_screen_look(Atomics.load(ring, E.WIDTH), Atomics.load(ring, E.HEIGHT));
    dx.tm_u_look(performance.now());
    Atomics.wait(ring, E.WRITE, written, LOOK_MS);
  }
}
