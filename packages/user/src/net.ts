// The network's thread: the network cards' frames, the services of their networks this tab serves (DHCP, DNS, the
// gateway) and the guests' internet through the relay, as the system product's network thread does (it is that
// thread: packages/runtime's net-thread.ts, on the devices' module, which exports the same functions: tm_net_host).
import { EngineThread } from "@tidemarksh/engine";
import { runNetwork } from "@tidemarksh/runtime/net-thread";
import { devicesInstance } from "./devices.ts";
import type { NetMessage, NetStart } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
const post = (m: NetMessage) => port.post(m);
const log = (text: string) => post({ kind: "log", text });
port.listen((m) => {
  if ((m as NetStart).kind === "start") void serve(m as NetStart);
});

async function serve(s: NetStart) {
  // (the cards write the frames that come into the guest's RAM, and interrupt the CPUs: the engine's module too)
  const engine = new EngineThread(s.engine.module, s.engineMemory, s.guest, s.engine.shared, s.engineRoom, [], log);
  const devices = devicesInstance(s.devices, s.guest, engine.exports, s.devicesRoom, [], log);
  await runNetwork(
    devices.raw as never,
    s.devices.memory,
    s.nics,
    s.networks,
    s.relay,
    log,
    (network, leases) => post({ kind: "leases", network, leases }),
    (link) => post({ kind: "relay", link }),
  );
}
