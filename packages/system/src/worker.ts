// A thread of a running machine. Every thread instantiates the machine's wasm module on its memory and the guest's,
// beside the engine's module on the engine's memory and the guest's (`EngineThread`), and gives each its imports. The
// first builds the machine and runs processor 0; the others run a processor each, look at the devices every
// millisecond, serve the disk (the one thread that opens the disk image's file), carry the network, or translate for
// the processors. Console output, logs and the end are posted to the page.

import {
  type FileAt,
  agentTake,
  type SyncAccessHandle,
  openFile,
  remoteHandle,
  storageImports,
} from "@tidemarksh/machine";
import {
  EngineThread,
  compileAhead,
  engineMemory,
  enterRoom,
  guestUnreplaced,
  rooms as roomsIn,
} from "@tidemarksh/engine";
import {
  GUEST32_MIB,
  type CompilerStart,
  CTL,
  EVENTS,
  EVENT_KEY,
  EVENT_MOUSE,
  EVENT_POINTER,
  EVENT_WHEEL,
  type FirstStart,
  INPUT_BYTES,
  type ThreadStart,
  type VmMessage,
} from "./shared.ts";
import { runNetwork } from "@tidemarksh/net";
import { readMemory, readWhole, writeMemory, writeWhole } from "./saved-state.ts";

// (the worker's global scope, typed as much as is used: the DOM types describe the page, not a worker)
const scope = globalThis as unknown as {
  postMessage(message: unknown): void;
  onmessage: ((event: MessageEvent) => void) | null;
  addEventListener(type: "unhandledrejection", listener: (event: { reason: unknown }) => void): void;
};
const post = (message: VmMessage) => scope.postMessage(message);
// (a thread that fails outside the module's own reports says why in the machine's log, with where)
scope.addEventListener("unhandledrejection", (event) => {
  const reason = event.reason;
  post({
    type: "log",
    text: `a thread of the machine failed: ${reason instanceof Error ? (reason.stack ?? reason.message) : String(reason)}`,
  });
});

/** Pages the module asks for at the start (`--initial-memory` in `cargo xtask wasm`). */
const INITIAL_PAGES = 1024;
/** A VirGL GPU's machine: the memory from the start up to the end of the OpenGL renderer's room ([64 MiB, 256 MiB)),
 *  and with the guest's Vulkan up to the end of the Vulkan renderer's ([256 MiB, 512 MiB)). */
const VIRGL_PAGES = 4096;
const VULKAN_PAGES = 8192;
/** The start of the renderer's room: the module's allocator must not reach it. */
const VIRGL_BASE = 64 << 20;

scope.onmessage = async (event: MessageEvent<FirstStart | ThreadStart | CompilerStart>) => {
  const start = event.data;
  if (start.role === "compiler") {
    void compileAhead(start, (text) => post({ type: "log", text }));
    return;
  }
  // the files thread holds the disk images (storage 0, 1, ...), the firmware's variable store (the storage after
  // them) and the images the disks are over (after it)
  const files: SyncAccessHandle[] = [];
  if (start.role === "disk") {
    const opened = async (k: number, open: () => Promise<SyncAccessHandle>) => {
      try {
        files[k] = await open();
      } catch (error) {
        post({ type: "log", text: `disk: a file of the machine cannot be opened: ${String(error)}` });
      }
    };
    // (the CD/DVD images after the disks, for the drives that hold one; then the variable store)
    const cdFiles = start.cds.filter((cd) => cd !== null).map((cd) => cd.file);
    // (the CD/DVD images are only read, as others may read them too)
    const own: { at: FileAt | null; readOnly: boolean }[] = [
      ...start.disks.map((d) => ({ at: d.file, readOnly: false })),
      ...cdFiles.map((at) => ({ at, readOnly: true })),
      { at: start.vars, readOnly: false },
    ];
    for (const [k, f] of own.entries()) {
      const at = f.at;
      if (at !== null) await opened(k, () => openFile(at, { readOnly: f.readOnly }));
    }
    for (const [k, b] of start.below.entries()) {
      // (a copy of a file at a URL, filled as it is read; an image below is only read, as other machines may too)
      const r = b.remote;
      await opened(own.length + k, async () =>
        r === undefined
          ? openFile(b.file, { readOnly: true })
          : remoteHandle(await openFile(b.file), await openFile(r.fetched, { create: true }), r.url, r.size),
      );
    }
  }
  const ctl = new Int32Array(start.ctl);
  const input = new Uint8Array(start.input);
  const memory =
    start.role === "first"
      ? // (a VirGL GPU's renderer lives in [64 MiB, 256 MiB) of this memory, which the module's allocator then never
        // uses)
        new WebAssembly.Memory({
          initial: start.screen !== "virgl" ? INITIAL_PAGES : start.vulkan ? VULKAN_PAGES : VIRGL_PAGES,
          maximum: 65536,
          shared: true,
        })
      : start.memory;
  // the guest's memory: the store of guest RAM (the module grows it to the machine's size when it builds it)
  const guest = start.role === "first" ? guestMemory(start.ramMib) : start.guest;
  const module = start.role === "first" ? new WebAssembly.Module(start.wasm as BufferSource) : start.module;
  // the engine's module on its memory (this thread's room there; the first thread uses the module's own), with a
  // processor's ports from the threads that compile ahead
  const engine = new EngineThread(
    start.role === "first" ? new WebAssembly.Module(start.engineWasm as BufferSource) : start.engineModule,
    start.role === "first" ? engineMemory() : start.engineMemory,
    guest,
    start.engine,
    start.role === "first" ? null : start.engineRoom,
    start.role === "first" || start.role === "cpu" ? start.mods : [],
    (text) => post({ type: "log", text }),
  );
  // The buffer object changes when the memory grows: it is taken at every use. (A wasm i32 arrives signed: addresses
  // above 2 GiB are negative until made unsigned.)
  const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr >>> 0, len);
  const text = (ptr: number, len: number) => new TextDecoder().decode(bytes(ptr, len).slice());

  const host = {
    host_now_ns: () => (performance.timeOrigin + performance.now()) * 1e6,
    host_wall_ms: () => Date.now(),
    host_console_out: (ptr: number, len: number) => {
      Atomics.store(ctl, CTL.CONSOLE_AT, Math.floor(Date.now() / 1000));
      post({ type: "console", bytes: bytes(ptr, len).slice() });
    },
    host_console_in: (ptr: number, len: number) => {
      const out = bytes(ptr, len);
      let head = Atomics.load(ctl, CTL.INPUT_HEAD);
      const tail = Atomics.load(ctl, CTL.INPUT_TAIL);
      let n = 0;
      while (n < len && head !== tail) {
        out[n++] = input[head];
        head = (head + 1) % INPUT_BYTES;
      }
      Atomics.store(ctl, CTL.INPUT_HEAD, head);
      return n;
    },
    host_agent_out: (ptr: number, len: number) => post({ type: "agent", bytes: bytes(ptr, len).slice() }),
    host_agent_in: (ptr: number, len: number) => agentTake(start.agent, bytes(ptr, len)),
    host_random: () => crypto.getRandomValues(new Uint32Array(1))[0],
    // (a network card sent frames: the network thread waits on this word)
    host_notify: (ptr: number) => Atomics.notify(new Int32Array(memory.buffer), (ptr >>> 0) / 4),
    ...storageImports(files, bytes, (error) => post({ type: "log", text: `disk: ${String(error)}` })),
    host_log: (ptr: number, len: number) => post({ type: "log", text: text(ptr, len) }),
    // whether the guest's Vulkan is offered (its renderer then runs in the GPU worker on this memory)
    host_vulkan: () => (start.vulkan ? 1 : 0),
  };

  const instance = new WebAssembly.Instance(module, {
    env: { memory, guest, tm_guest_unreplaced: guestUnreplaced },
    host,
    engine: engine.exports,
  });
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const x = instance.exports as Record<string, any>;
  // this thread's own stack and thread-local block (the first thread uses the module's)
  if (start.role !== "first") enterRoom(x, start);
  // the machine's answers to the engine's questions
  engine.connect(instance.exports);
  // A processor runs until the machine stops; whenever its run gives the thread back (modules were sent to it), the
  // engine takes them.
  const runCpu = async (k: number) => {
    while (x.tm_run_cpu(k) === 1) await engine.takeSent();
    engine.close();
  };

  if (start.role === "devices") {
    // timers and the console, every millisecond; a stop, the power button, the screen size and the keys and pointer
    // from the page are passed on
    const events = new Int32Array(start.events);
    const takeEvents = () => {
      let read = Atomics.load(events, EVENTS.READ);
      const write = Atomics.load(events, EVENTS.WRITE);
      while (read !== write) {
        const at = EVENTS.FIRST + read * EVENTS.SIZE;
        const [kind, a, b, c] = [events[at], events[at + 1], events[at + 2], events[at + 3]];
        // (a key the guest is not ready for stays in the ring, and what came after it waits behind it)
        if (kind === EVENT_KEY && x.tm_key(a, b) === 0) break;
        if (kind === EVENT_POINTER) x.tm_pointer?.(a, b, c);
        else if (kind === EVENT_WHEEL) x.tm_wheel?.(a);
        else if (kind === EVENT_MOUSE) x.tm_mouse?.(a, b, c);
        read = (read + 1) % EVENTS.COUNT;
      }
      Atomics.store(events, EVENTS.READ, read);
    };
    let refused = false;
    // (the machine's state in the log when the console stays silent, if asked: the last time it was written)
    let described = 0;
    const room = 1 << 16;
    let dump = 0;
    Atomics.store(ctl, CTL.CONSOLE_AT, Math.floor(Date.now() / 1000));
    for (;;) {
      takeEvents();
      if (start.describe > 0) {
        const now = Math.floor(Date.now() / 1000);
        const quiet = now - Atomics.load(ctl, CTL.CONSOLE_AT);
        if (quiet >= start.describe && now - described >= 600) {
          described = now;
          if (dump === 0) dump = x.tm_alloc(room) >>> 0;
          const n = x.tm_describe(dump, room);
          post({ type: "log", text: `the console has been silent ${quiet} s; the machine:\n${text(dump, n)}` });
        }
      }
      const polled = x.tm_poll(
        Atomics.load(ctl, CTL.STOP),
        Atomics.exchange(ctl, CTL.POWER_BUTTON, 0),
        Atomics.load(ctl, CTL.SCREEN_W),
        Atomics.load(ctl, CTL.SCREEN_H),
        Atomics.load(ctl, CTL.PAUSED),
        Atomics.load(ctl, CTL.SAVE),
        Atomics.load(ctl, CTL.COLS),
        Atomics.load(ctl, CTL.ROWS),
      );
      if (polled === 1) break;
      // the state cannot be taken (the GPU worker's renderer holds the guest's 3D): said once while it is asked
      if (polled === 3 && !refused) {
        refused = true;
        post({
          type: "save-failed",
          why: "the guest uses 3D (OpenGL through the VirGL GPU), which is kept in the browser's GPU, not in the machine's state",
        });
      }
      if (Atomics.load(ctl, CTL.SAVE) === 0) refused = false;
      // the machine's state was taken (it stands frozen): write it with guest memory
      if (polled === 2) await writeSaved(x, start, memory, guest);
      Atomics.wait(ctl, CTL.TICK, 0, 1);
    }
    return;
  }
  if (start.role === "disk") {
    // (without the file, the module stops the machine with the reason)
    x.tm_run_disk();
    for (const file of files) file?.close();
    post({ type: "disk-closed" });
    return;
  }
  if (start.role === "cpu") {
    await runCpu(start.cpu);
    return;
  }
  if (start.role === "translate") {
    // (for as long as the machine runs)
    (engine.exports.tm_translate as () => void)();
    return;
  }
  if (start.role === "net") {
    await runNetwork(
      x as never,
      memory,
      start.nics,
      start.networks,
      start.relay,
      (line) => post({ type: "log", text: line }),
      (network, leases) => post({ type: "leases", network, leases }),
      (link) => post({ type: "relay", link }),
      start.portal,
    );
    return;
  }
  const first = start as FirstStart;

  const place = (data: Uint8Array) => {
    const ptr = x.tm_alloc(data.length) >>> 0;
    bytes(ptr, data.length).set(data);
    return ptr;
  };
  const cmdline = new TextEncoder().encode(first.cmdline);
  const id = new TextEncoder().encode(first.id);
  const cpuModel = new TextEncoder().encode(first.cpuModel);
  const sizes = new Uint8Array(new Float64Array(first.disks.map((disk) => disk.bytes)).buffer);
  // (an empty drive: -1)
  const cdSizes = new Uint8Array(new Float64Array(first.cds.map((cd) => cd?.bytes ?? -1)).buffer);
  const boot = new Uint8Array(first.bootOrder.map((kind) => ({ disk: 0, cdrom: 1, network: 2 })[kind]));
  const seed = packNamed(first.seed.map((file) => ({ name: file.name, text: file.data })));
  const fwCfg = packNamed(first.fwCfg);
  const oem = packList(first.smbiosStrings.map((text) => new TextEncoder().encode(text)));
  const macs = new Uint8Array(first.nics.flatMap((nic) => nic.mac.split(":").map((byte) => Number.parseInt(byte, 16))));
  const [d, s, cd, b, m, w, o, f, v, k, i, c, n, u] = [
    place(sizes),
    place(seed),
    place(cdSizes),
    place(boot),
    place(macs),
    place(fwCfg),
    place(oem),
    place(first.firmware),
    place(first.firmwareVars),
    place(first.kernel),
    place(first.initrd),
    place(cmdline),
    place(id),
    place(cpuModel),
  ];
  // a VirGL GPU's renderer goes above the module's allocator's first chunk
  if (first.screen === "virgl") {
    const heapEnd = (x.__heap_end as WebAssembly.Global).value >>> 0;
    const pages = start.vulkan ? VULKAN_PAGES : VIRGL_PAGES;
    if (heapEnd > VIRGL_BASE || memory.buffer.byteLength < pages * 65536) {
      post({
        type: "log",
        text: `boot: the memory leaves no room for the 3D renderer (the module's heap ends at ${heapEnd})`,
      });
      post({ type: "ended", code: -1 });
      return;
    }
  }
  // (the images the disks are over: the storages after the variable store's, by the names the disks give them)
  const belowAt = first.disks.length + first.cds.filter((cd) => cd !== null).length + 1;
  first.below.forEach((b, k) => {
    const name = new TextEncoder().encode(b.name);
    x.tm_below(belowAt + k, place(name), name.length);
  });
  const booted = x.tm_boot(
    first.cpus,
    first.ramMib,
    d,
    first.disks.length,
    s,
    seed.length,
    cd,
    first.cds.length,
    b,
    boot.length,
    m,
    first.nics.length,
    w,
    fwCfg.length,
    o,
    oem.length,
    first.screen === "vga" ? 1 : first.screen === "virtio" ? 2 : first.screen === "virgl" ? 3 : 0,
    f,
    first.firmware.length,
    v,
    first.firmwareVars.length,
    k,
    first.kernel.length,
    i,
    first.initrd.length,
    c,
    cmdline.length,
    n,
    id.length,
    u,
    cpuModel.length,
  );
  if (booted !== 0) {
    post({ type: "ended", code: -1 });
    return;
  }
  // a suspended machine: its guest memory and its state back before any processor runs
  if (first.restore && first.suspend !== null) {
    try {
      const [at, len] = backing(x, memory);
      const file = await openFile(first.suspend.memory);
      try {
        readMemory(file, new Uint8Array(guest.buffer, at, len));
      } finally {
        file.close();
      }
      const stateFile = await openFile(first.suspend.state);
      const state = readWhole(stateFile);
      stateFile.close();
      const ptr = x.tm_alloc(state.length) >>> 0;
      bytes(ptr, state.length).set(state);
      if (x.tm_restore(ptr, state.length) !== 0) {
        post({ type: "ended", code: -1 });
        return;
      }
      post({ type: "restored" });
    } catch (error) {
      post({ type: "log", text: `restore: ${error instanceof Error ? error.message : String(error)}` });
      post({ type: "ended", code: -1 });
      return;
    }
  }
  // room in each module for the other processors' threads, the device thread, the disk thread, the network thread
  // and the thread the engine translates on
  const filesThread =
    first.disks.length > 0 || first.cds.some((cd) => cd !== null) || first.vars !== null || first.seed.length > 0;
  const threads = first.cpus + (filesThread ? 1 : 0) + (first.nics.length > 0 ? 1 : 0) + 1;
  const rooms = roomsIn(x, threads);
  const engineRooms = engine.rooms(threads);
  if (first.screen) {
    post({
      type: "display",
      at: x.tm_display() >>> 0,
      gpu: x.tm_gpu_link() >>> 0,
      vulkan: x.tm_gpu_vulkan_link() >>> 0,
    });
  }
  post({
    type: "threads",
    module,
    memory,
    guest,
    rooms,
    engineModule: engine.module,
    engineMemory: engine.memory,
    engineRooms,
  });
  await runCpu(0);
  post({ type: "ended", code: x.tm_end() });
};

/** Named texts as `tm_boot` takes them (the seed's files, the fw_cfg items): each its name and its bytes. */
function packNamed(items: { name: string; text: string }[]): Uint8Array {
  return packList(items.flatMap((item) => [new TextEncoder().encode(item.name), new TextEncoder().encode(item.text)]));
}

/** Pieces one after another, each its length (32-bit little-endian) and bytes. */
function packList(pieces: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(pieces.reduce((sum, piece) => sum + 4 + piece.length, 0));
  const view = new DataView(out.buffer);
  let at = 0;
  for (const piece of pieces) {
    view.setUint32(at, piece.length, true);
    out.set(piece, at + 4);
    at += 4 + piece.length;
  }
  return out;
}

/** The guest's memory, shared, one page to begin with: 32-bit (up to 4 GiB) for a machine of at most 4,096 MiB of
 *  guest memory, as the 32-bit VM module takes it; else 64-bit, up to 16 GiB (V8's limit). */
function guestMemory(mib: number): WebAssembly.Memory {
  if (mib <= GUEST32_MIB) return new WebAssembly.Memory({ initial: 1, maximum: 65536, shared: true });
  // (the address type is not in the DOM's types yet)
  return new WebAssembly.Memory({ address: "i64", initial: 1n, maximum: 262144n, shared: true } as never);
}

/** Where guest memory's store is in the guest's memory, and its length. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
function backing(x: Record<string, any>, memory: WebAssembly.Memory): [number, number] {
  const place = x.tm_alloc(16) >>> 0;
  x.tm_backing(place);
  const view = new DataView(memory.buffer, place, 16);
  return [Number(view.getBigUint64(0, true)), Number(view.getBigUint64(8, true))];
}

/** Write the machine's state the module took (Suspend) and guest memory to the storage; the page hears how it went. */
async function writeSaved(
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  x: Record<string, any>,
  start: ThreadStart,
  memory: WebAssembly.Memory,
  guest: WebAssembly.Memory,
): Promise<void> {
  post({ type: "saving" });
  try {
    if (start.suspend === null) throw new Error("the machine has nowhere to save its state");
    const [at, len] = backing(x, memory);
    const file = await openFile(start.suspend.memory, { create: true });
    let written: number;
    try {
      written = writeMemory(file, new Uint8Array(guest.buffer, at, len));
    } finally {
      file.close();
    }
    const place = x.tm_alloc(16) >>> 0;
    x.tm_saved(place);
    const view = new DataView(memory.buffer, place, 16);
    const [ptr, n] = [Number(view.getBigUint64(0, true)), Number(view.getBigUint64(8, true))];
    const stateFile = await openFile(start.suspend.state, { create: true });
    try {
      writeWhole(stateFile, new Uint8Array(memory.buffer, ptr, n).slice());
    } finally {
      stateFile.close();
    }
    post({ type: "saved", bytes: written });
  } catch (error) {
    post({ type: "save-failed", why: error instanceof Error ? error.message : String(error) });
  }
}
