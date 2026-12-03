# Networks

## Between machines

Create networks on the **Networks** page, and connect machines' network cards to them in each machine's settings.
Machines on the same network can reach each other, across tabs. Each network has DHCP, DNS
(`<name>.tidemark.internal`) and a gateway.

## Internet

The browser can't connect to the internet for the guest, so traffic goes through a relay. On vm.tidemark.sh, its own
relay is set, and the first network (**Default**) reaches the internet through it. To use another, set its address on
the **Networks** page: `ws://127.0.0.1:8765/` for one on your computer, or a `wss://` address
([Running a relay](../hosting/relay.md)). A network reaches the internet when **Internet** is on in its settings.

TCP and UDP work. Ping to the internet does not.
