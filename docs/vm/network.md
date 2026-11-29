# Networks

## Between machines

On the **Networks** page you make virtual networks, and in a machine's settings you plug its network cards into
them. Machines on the same network reach each other, in any tab of this browser: one tab serves each network with
DHCP, DNS for the machines' names (under `tidemark.internal`) and a gateway.

## The internet

A browser cannot open connections to the internet for a guest, so the app sends the guests' traffic through a
**relay**, a small server you run or one you were given ([Running a relay](../hosting/relay.md)). Set its address
(`wss://...`, or `ws://127.0.0.1:8765/` for one on your computer) on the **Networks** page.

Through the relay, a guest has TCP and UDP to the internet. Ping (ICMP) to addresses outside the machine's network
gets no answer: the relay does not carry it.
