# Networks

## Between machines

A user makes virtual networks in the app and plugs machines' network cards (virtio) into them. A network spans the
browser's tabs: frames go between them over a `BroadcastChannel`. One tab per network serves it
(`crates/io/netstack`): DHCP, DNS for the machines' names under `tidemark.internal`, and a gateway that answers
ping.

Each machine has a **network thread** (`packages/net`, with the module's side in `crates/io/net-host`): it moves
frames between the machine's cards and the networks, runs the services of the networks this tab serves, and carries
the guests' connections to the internet.

## To the internet: the relay

A browser cannot open TCP or UDP connections, so the guests' internet goes through a **relay**: a small server that
opens them on the guest's behalf (`crates/io/relay`, `tm-relay`). The page and the relay speak the Wisp protocol
(`crates/io/relay-proto`, v1 and v2.1): many TCP and UDP streams over one WebSocket. The gateway ends the guest's
TCP connections in the page and carries their bytes over Wisp streams; UDP datagrams go as they are.

ICMP does not cross the relay: a ping to an address outside the machine's network gets no answer.

The relay also carries downloads into the browser's storage (an image from a URL: `crates/io/download`, which
speaks TLS and HTTP in the page over a Wisp stream).

[Running a relay](../hosting/relay.md) says how to start one, and what it allows.
