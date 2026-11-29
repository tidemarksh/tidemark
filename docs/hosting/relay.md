# Running a relay

The relay opens the guests' TCP and UDP connections and downloads files for the page. It speaks Wisp over a
WebSocket, so any Wisp server works.

```
cargo run --release -p tm-relay
```

This listens on `127.0.0.1:8765`. Set `ws://127.0.0.1:8765/` on the app's **Networks** page. Browsers allow a relay
without TLS only on the same computer.

## Options

```
tm-relay [--listen ADDRESS:PORT] [--allow-origin ORIGIN]... [--user NAME --password PASSWORD]
         [--tls-cert FILE --tls-key FILE] [--behind-tls-proxy] [--allow-private] [--buffer PACKETS] [--quiet]
```

| Option                    | Meaning                                                                                                                           |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| `--listen`                | address and port                                                                                                                  |
| `--allow-origin`          | page origins to serve (repeatable). By default a local relay serves the development server, and a public one serves every origin. |
| `--user`, `--password`    | require a user name and password (or `TM_RELAY_PASSWORD`)                                                                         |
| `--tls-cert`, `--tls-key` | TLS with PEM files                                                                                                                |
| `--behind-tls-proxy`      | TLS is handled by a proxy in front                                                                                                |
| `--allow-private`         | let a public relay connect to private and local addresses                                                                         |

ICMP (ping) is not forwarded.
