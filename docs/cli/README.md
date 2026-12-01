# The `tidemark` command

Light machines from the terminal, on the SDK in Node.js ([SDK](../sdk/README.md)): `npx tidemark` where
`@tidemarksh/sdk` is installed, `npx @tidemarksh/sdk` anywhere. From a checkout, run `packages/sdk/src/node/cli.ts`
with Node.js (TypeScript through `tests/user/ts-loader.mjs`).

|                                  |                                                   |
| -------------------------------- | ------------------------------------------------- |
| `tidemark`                       | a machine in the terminal (below)                 |
| [`tidemark prepare`](prepare.md) | a machine for a page to resume instead of booting |

## A machine in the terminal

```sh
tidemark [--arch x86_64|aarch64|riscv64] [--cpus N] [--mem MIB] [--disk GIB] [--data FILE] [--image FILE|URL] [--user NAME]
```

Boots Debian 13 (its cloud image, fetched once into `~/.cache/tidemark`; on RISC-V its generic image, as Debian makes
no cloud image for it) on a light machine, with its console in your
terminal. Log in as `dev`, password `dev` (with `--user`, the name you give; the password is the same as the name). `--data` keeps the
disk in a file; without it, the disk is deleted when the machine stops. Ctrl-] quits.
