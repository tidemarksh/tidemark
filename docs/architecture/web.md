# The page

## A running machine

Each running machine lives in a tab of its own (the machine tab); the management tab shows them
(`packages/runtime/src/tabs.ts`). A machine runs in workers on shared memory (`packages/runtime/src/vm/`):

- a thread for each processor, which runs the engine's processor and the machine's devices it reaches;
- the threads of the engine: the one that translates, four that compile ahead (`packages/engine`);
- the thread that holds the machine's files and serves its disks;
- the network thread (`packages/net`) and, with a 3D screen, the GPU worker (`packages/display`).

Every thread instantiates the machine's module on its memory and the guest's, beside the engine's module on the
engine's memory (`vm/worker.ts`). Shared memory needs a cross-origin isolated page: the development server and the
preview add the headers (`Cross-Origin-Opener-Policy`, `Cross-Origin-Embedder-Policy`).

## Memories

| Memory                     | What is in it                                                                                                                                                           |
| -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| the guest's                | guest RAM, the store of the machine's own data (firmware's code, a frame buffer), the place the engine and the product share; 64-bit when the guest has more than 4 GiB |
| the machine's module's     | the machine's devices and its Rust heap; the GPU renderers' room, with a 3D screen                                                                                      |
| the engine's               | the processors' blocks, the engine's heap; translated code addresses it                                                                                                 |
| the store of built modules | the bytes of translated code's modules, read by every thread                                                                                                            |

## Storage

Machines, disk images and saved states are kept in the browser's origin-private file system (OPFS):
`store.ts` (the saved machines and images), `vm/images.ts` and `vm/image-worker.ts` (making, importing, exporting
disks, with the machine's module on a memory of its own), `vm/saved-state.ts` (a suspended machine's memory, without
its zero chunks, and its state). Nothing is sent to a server.

## The app

`packages/webui` is the app (Solid, built with Vite+): the machine list, creating a machine, disks, networks, the
relay's settings, and the machine's screen with its terminal. It reaches machines only through
`@tidemarksh/runtime` (machines) and `@tidemarksh/user` (light machines); what a machine kind offers comes from
its `machine.json`. `packages/portal` is to open servers running in a guest in the browser, from an origin apart
from the app's; it is not built yet.
