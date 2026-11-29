# The page

## Threads

Each running machine has its own tab (`packages/machine/src/tabs.ts`), with these workers on shared memory:

- one thread per processor
- the engine's translation thread and four compile threads
- a thread for the machine's files
- the network thread, and the GPU worker for 3D

Shared memory needs cross-origin isolation. The development server sets the headers.

## Memories

| Memory         | Contents                                                                         |
| -------------- | -------------------------------------------------------------------------------- |
| guest          | guest RAM, firmware, frame buffer, the area shared by the engine and the product |
| machine module | devices, the module's heap, the GPU renderers' area                              |
| engine         | processor blocks, the engine's heap                                              |
| store          | translated modules                                                               |

## Storage

Machines, disks and saved states are kept in OPFS (`packages/machine/src/store.ts`, `packages/system/src/images.ts`, `packages/system/src/saved-state.ts`). Nothing is
uploaded.

## The app

`apps/vm` is built with Solid and Vite+. It uses machines only through `@tidemarksh/machine`, `@tidemarksh/system` and
`@tidemarksh/user`, and reads each kind's `machine.json`.
