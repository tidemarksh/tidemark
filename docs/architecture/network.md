# Networks

## Between machines

Machines' network cards plug into virtual networks. Frames travel between tabs over a `BroadcastChannel`. One tab
per network runs its DHCP, DNS (`*.tidemark.internal`) and gateway (`crates/io/netstack`).

Each machine has a network thread (`packages/io/net`, with `crates/io/net-host` on the module side).

## The relay

Browsers can't open TCP or UDP connections, so guest traffic to the internet goes through a relay
(`crates/io/relay`). The page and the relay speak Wisp (`crates/io/relay-proto`), which carries many TCP and UDP
streams over one WebSocket. The gateway terminates the guest's TCP connections and forwards the data.

ICMP is not forwarded, so ping to the internet gets no reply.

Downloads from URLs also go through the relay (`crates/io/download` speaks TLS and HTTP in the page).

See [Running a relay](../hosting/relay.md).
