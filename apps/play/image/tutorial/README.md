# Welcome

This editor is Code OSS. Its server, the languages and the coding agent run in a Debian machine in this browser tab:
nothing here runs on a server.

This folder has the same small web server in four languages:

| Folder    | Language              | Run it              | Its address           |
| --------- | --------------------- | ------------------- | --------------------- |
| `rust/`   | Rust                  | `cargo run`         | http://localhost:3001 |
| `go/`     | Go                    | `go run .`          | http://localhost:3002 |
| `python/` | Python                | `python3 server.py` | http://localhost:3003 |
| `node/`   | TypeScript on Node.js | `node server.ts`    | http://localhost:3004 |

## 1. Read the code

Open `go/main.go`, or another one. Hover over a name to see its type, type `http.` to see what comes after it, and
press F12 on a name to go to where it is defined. The languages' servers (rust-analyzer, gopls, basedpyright and
TypeScript's) do this, in the machine.

## 2. Run it

Open a terminal (**Terminal → New Terminal**, or <kbd>Ctrl</kbd>+<kbd>`</kbd>) and run:

```sh
cd go
go run .
```

## 3. Open it in a tab

Click the address the server prints, `http://localhost:3002`, with <kbd>Ctrl</kbd> held. The page opens in a tab of
its own, at an address of its own, as any website does. It comes from the program you just ran in this machine.

## 4. Ask the coding agent

The **Claude Code** tab next to this one runs Claude Code. Sign in with your own account: it shows a link to open, then
asks for the code the link gives you. Then ask it something, for example:

> Add an /api/time address to the Go server that answers the current time as JSON.

Stop the server (<kbd>Ctrl</kbd>+<kbd>C</kbd>), run it again (step 2) and open `http://localhost:3002/api/time`.

Codex CLI (`codex`), Gemini CLI (`gemini`) and OpenCode (`opencode`) are here too: run them in a terminal.

## And more

The machine has Docker, with nginx's image already in it:

```sh
docker run --rm -p 8080:80 nginx:alpine
```

Then open `http://localhost:8080` the same way.
