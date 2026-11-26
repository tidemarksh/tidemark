// A thread of a running machine. Every thread instantiates the VM's wasm module on the one shared memory and gives it
// its imports. The first builds the machine and runs processor 0; the others run a processor each, look at the
// devices every millisecond, or serve the disk (the one thread that opens the disk image's file). Console output,
// logs and the end are posted to the page.

import {
  CTL,
  EVENTS,
  EVENT_KEY,
  EVENT_MOUSE,
  EVENT_POINTER,
  EVENT_WHEEL,
  type FirstStart,
  INPUT_BYTES,
  STORE_PIECE,
  type ThreadRoom,
  type ThreadStart,
  type VmMessage,
} from "./shared.ts";
import { runNetwork } from "./net-thread.ts";
import { readMemory, readWhole, writeMemory, writeWhole } from "./saved-state.ts";
import { type SyncAccessHandle, openSyncHandle, storageImports } from "./storage.ts";
import { adaptExports, adaptImports, memory64, signatures, value } from "./wasm64.ts";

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

/** A 64-bit function table, as JavaScript reaches it: indices and sizes are BigInts. */
interface Table64 {
  readonly length: bigint;
  grow(delta: bigint, value: unknown): bigint;
  set(index: bigint, value: unknown): void;
}

/** The stack of each thread other than the first. */
const STACK_BYTES = 8 << 20;
/** Pages the module asks for at the start (`--initial-memory` in `cargo xtask wasm`). */
const INITIAL_PAGES = 1024;
/** A VirGL GPU's machine: the memory from the start up to the end of the renderer's room. */
const VIRGL_PAGES = 4096;
/** The start of the renderer's room: the module's allocator must not reach it. */
const VIRGL_BASE = 64 << 20;

scope.onmessage = async (event: MessageEvent<FirstStart | ThreadStart>) => {
  const start = event.data;
  // the files thread holds the disk images (storage 0, 1, ...) and the firmware's variable store (the storage after
  // them)
  const files: SyncAccessHandle[] = [];
  if (start.role === "disk") {
    // (the CD/DVD images after the disks, for the drives that hold one; then the variable store)
    const cdFiles = start.cds.filter((cd) => cd !== null);
    for (const [k, file] of [...start.disks, ...cdFiles, start.vars].entries()) {
      if (file === null) continue;
      try {
        files[k] = await openSyncHandle(file.path);
      } catch (error) {
        post({ type: "log", text: `disk: a file of the machine cannot be opened: ${String(error)}` });
      }
    }
  }
  const ctl = new Int32Array(start.ctl);
  const input = new Uint8Array(start.input);
  const memory =
    start.role === "first"
      ? // (a VirGL GPU's renderer lives in [64 MiB, 256 MiB) of this memory, which the module's allocator then never
        // uses)
        memory64(start.screen === "virgl" ? VIRGL_PAGES : INITIAL_PAGES)
      : start.memory;
  const module = start.role === "first" ? new WebAssembly.Module(start.wasm as BufferSource) : start.module;
  // the types of the module's functions that pass 64-bit values (read once, by the first thread)
  const sigs = start.role === "first" ? signatures(start.wasm) : start.signatures;
  // The buffer object changes when the memory grows: it is taken at every use.
  const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr, len);
  const text = (ptr: number, len: number) => new TextDecoder().decode(bytes(ptr, len).slice());
  const piece = (buffers: SharedArrayBuffer[], at: number, len: number) =>
    new Uint8Array(buffers[Math.floor(at / STORE_PIECE)], at % STORE_PIECE, len);

  let table!: WebAssembly.Table;
  let tableBase = 0;
  let stub: unknown;
  let unitImports!: WebAssembly.Imports;
  // every index of the region holds a function: the stub until a unit is installed (the table is 64-bit, as the
  // module is: its indices and size are BigInts)
  const table64 = () => table as unknown as Table64;
  const length = () => Number(table64().length);
  const ensure = (index: number) => {
    if (index >= length()) table64().grow(BigInt(Math.max(index + 1 - length(), 4096)), stub);
  };
  const put = (index: number, f: unknown) => table64().set(BigInt(index), f);

  // views of the guest Vulkan renderer's memory, made again when it has grown (its buffer object then changes)
  let rendererViews:
    | { buffer: ArrayBufferLike; bytes: Uint8Array; halves: Int16Array; words: Int32Array; longs: BigInt64Array }
    | undefined;
  const renderer = () => {
    const buffer = start.venus!.buffer;
    if (rendererViews?.buffer !== buffer) {
      rendererViews = {
        buffer,
        bytes: new Uint8Array(buffer),
        halves: new Int16Array(buffer),
        words: new Int32Array(buffer),
        longs: new BigInt64Array(buffer),
      };
    }
    return rendererViews;
  };

  const host = {
    host_now_ns: () => (performance.timeOrigin + performance.now()) * 1e6,
    host_wall_ms: () => Date.now(),
    host_console_out: (ptr: number, len: number) => post({ type: "console", bytes: bytes(ptr, len).slice() }),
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
    host_random: () => crypto.getRandomValues(new Uint32Array(1))[0],
    // (a network card sent frames: the network thread waits on this word)
    host_notify: (ptr: number) => Atomics.notify(new Int32Array(memory.buffer), ptr / 4),
    ...storageImports(files, bytes, (error) => post({ type: "log", text: `disk: ${String(error)}` })),
    host_log: (ptr: number, len: number) => post({ type: "log", text: text(ptr, len) }),
    // The guest Vulkan renderer's memory, which the virtio GPU reaches.
    host_renderer: () => (start.venus !== null ? 1 : 0),
    // (an access of the guest's processors, through the host visible region, is one aligned piece of up to 8 bytes:
    // an atomic one, as the renderer's own are, so that each side sees the other's in order: the Venus ring's tail
    // written then its status read, against the status written then the tail read)
    host_renderer_read: (addr: number, ptr: number, len: number) => {
      const a = addr >>> 0;
      const v = renderer();
      if (len === 4 && a % 4 === 0) new DataView(memory.buffer).setInt32(ptr, Atomics.load(v.words, a / 4), true);
      else if (len === 8 && a % 8 === 0)
        new DataView(memory.buffer).setBigInt64(ptr, Atomics.load(v.longs, a / 8), true);
      else if (len === 2 && a % 2 === 0) new DataView(memory.buffer).setInt16(ptr, Atomics.load(v.halves, a / 2), true);
      else if (len === 1) bytes(ptr, 1)[0] = Atomics.load(v.bytes, a);
      else bytes(ptr, len).set(v.bytes.subarray(a, a + len));
    },
    host_renderer_write: (addr: number, ptr: number, len: number) => {
      const a = addr >>> 0;
      const v = renderer();
      if (len === 4 && a % 4 === 0) Atomics.store(v.words, a / 4, new DataView(memory.buffer).getInt32(ptr, true));
      else if (len === 8 && a % 8 === 0)
        Atomics.store(v.longs, a / 8, new DataView(memory.buffer).getBigInt64(ptr, true));
      else if (len === 2 && a % 2 === 0)
        Atomics.store(v.halves, a / 2, new DataView(memory.buffer).getInt16(ptr, true));
      else if (len === 1) Atomics.store(v.bytes, a, bytes(ptr, 1)[0]);
      else v.bytes.set(bytes(ptr, len), a);
    },
    host_renderer_load: (addr: number) => Atomics.load(renderer().words, (addr >>> 0) / 4),
    host_renderer_store: (addr: number, v: number) => {
      Atomics.store(renderer().words, (addr >>> 0) / 4, v);
    },
    host_renderer_ring: (addr: number) => {
      const words = renderer().words;
      Atomics.add(words, (addr >>> 0) / 4, 1);
      Atomics.notify(words, (addr >>> 0) / 4);
    },
    // Translated code: compiled here, synchronously, and put into this instance's own function table.
    host_table_base: () => tableBase,
    host_set_base: (at: number) => {
      (unitImports.env as Record<string, unknown>).ctx = new WebAssembly.Global(
        { value: "i64", mutable: false },
        BigInt(at),
      );
    },
    host_store_bytes: () => start.store.length * STORE_PIECE,
    host_store_put: (at: number, ptr: number, len: number) => {
      piece(start.store, at, len).set(bytes(ptr, len));
    },
    host_install: (index: number, at: number, len: number) => {
      try {
        // (a module is compiled from bytes that cannot change under the compiler: a copy)
        const code = piece(start.store, at, len).slice();
        const unit = new WebAssembly.Instance(new WebAssembly.Module(code), unitImports);
        ensure(index);
        put(index, unit.exports.f);
        return 1;
      } catch (error) {
        post({ type: "log", text: `a translated module was rejected: ${String(error)}` });
        return 0;
      }
    },
    host_ensure: (index: number) => ensure(index),
    host_clear: (index: number) => {
      ensure(index);
      put(index, stub);
    },
  };

  const instance = new WebAssembly.Instance(module, adaptImports({ env: { memory }, host }, sigs));
  // (its functions as JavaScript calls them: 64-bit values as numbers)
  const x = adaptExports(instance.exports, sigs);
  if (start.role !== "first") {
    // this thread's own stack and thread-local block (the first thread uses the module's)
    x.__stack_pointer.value = BigInt(start.stackTop - (start.stackTop % 16));
    x.__wasm_init_tls(start.tls);
  }
  table = x.__indirect_function_table;
  stub = x.tm_stub;
  tableBase = length();
  // the runtime functions translated code imports, by name: the module's exports with the machine kind's prefix
  const prefix = start.runtime;
  // (the exports themselves: wasm calls them, with 64-bit values as they are)
  const rt: WebAssembly.ModuleImports = Object.fromEntries(
    Object.entries(instance.exports)
      .filter(([name, f]) => name.startsWith(prefix) && typeof f === "function")
      .map(([name, f]) => [name.slice(prefix.length), f as WebAssembly.ImportValue]),
  );
  unitImports = { env: { memory, table }, rt };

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
    for (;;) {
      takeEvents();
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
      if (polled === 2) await writeSaved(x, start, memory);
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
    x.tm_run_cpu(start.cpu);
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
    );
    return;
  }
  const first = start as FirstStart;

  const place = (data: Uint8Array) => {
    const ptr = x.tm_alloc(data.length);
    bytes(ptr, data.length).set(data);
    return ptr;
  };
  const cmdline = new TextEncoder().encode(first.cmdline);
  const id = new TextEncoder().encode(first.id);
  const sizes = new Uint8Array(new Float64Array(first.disks.map((disk) => disk.bytes)).buffer);
  // (an empty drive: -1)
  const cdSizes = new Uint8Array(new Float64Array(first.cds.map((cd) => cd?.bytes ?? -1)).buffer);
  const boot = new Uint8Array(first.bootOrder.map((kind) => ({ disk: 0, cdrom: 1, network: 2 })[kind]));
  const seed = packNamed(first.seed.map((file) => ({ name: file.name, text: file.data })));
  const fwCfg = packNamed(first.fwCfg);
  const oem = packList(first.smbiosStrings.map((text) => new TextEncoder().encode(text)));
  const macs = new Uint8Array(first.nics.flatMap((nic) => nic.mac.split(":").map((byte) => Number.parseInt(byte, 16))));
  const [d, s, cd, b, m, w, o, f, v, k, i, c, n] = [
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
  ];
  // a VirGL GPU's renderer goes above the module's allocator's first chunk
  if (first.screen === "virgl") {
    const heapEnd = value(x.__heap_end as WebAssembly.Global);
    if (heapEnd > VIRGL_BASE || memory.buffer.byteLength < VIRGL_PAGES * 65536) {
      post({
        type: "log",
        text: `boot: the memory leaves no room for the 3D renderer (the module's heap ends at ${heapEnd})`,
      });
      post({ type: "ended", code: -1 });
      return;
    }
  }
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
  );
  if (booted !== 0) {
    post({ type: "ended", code: -1 });
    return;
  }
  // a suspended machine: its guest memory and its state back before any processor runs
  if (first.restore) {
    try {
      const [at, len] = backing(x, memory);
      const file = await openSyncHandle(first.suspend.memory);
      try {
        readMemory(file, new Uint8Array(memory.buffer, at, len));
      } finally {
        file.close();
      }
      const stateFile = await openSyncHandle(first.suspend.state);
      const state = readWhole(stateFile);
      stateFile.close();
      const ptr = x.tm_alloc(state.length);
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
  // room for the other processors' threads, the device thread and the disk thread
  const [tlsSize, tlsAlign] = [value(x.__tls_size), Math.max(value(x.__tls_align), 16)];
  const rooms: ThreadRoom[] = [];
  const filesThread =
    first.disks.length > 0 || first.cds.some((cd) => cd !== null) || first.vars !== null || first.seed.length > 0;
  const netThread = first.nics.length > 0;
  for (let n = 0; n < first.cpus + (filesThread ? 1 : 0) + (netThread ? 1 : 0); n++) {
    const stack = x.tm_alloc(STACK_BYTES);
    const raw = x.tm_alloc(tlsSize + tlsAlign);
    rooms.push({ stackTop: stack + STACK_BYTES, tls: Math.ceil(raw / tlsAlign) * tlsAlign });
  }
  if (first.screen) post({ type: "display", at: x.tm_display(), gpu: x.tm_gpu_link() });
  post({ type: "threads", module, signatures: sigs, memory, rooms });
  x.tm_run_cpu(0);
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

/** Where guest memory's store is in the module's memory, and its length. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
function backing(x: Record<string, any>, memory: WebAssembly.Memory): [number, number] {
  const place = x.tm_alloc(16);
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
): Promise<void> {
  post({ type: "saving" });
  try {
    const [at, len] = backing(x, memory);
    const file = await openSyncHandle(start.suspend.memory, { create: true });
    let written: number;
    try {
      written = writeMemory(file, new Uint8Array(memory.buffer, at, len));
    } finally {
      file.close();
    }
    const place = x.tm_alloc(16);
    x.tm_saved(place);
    const view = new DataView(memory.buffer, place, 16);
    const [ptr, n] = [Number(view.getBigUint64(0, true)), Number(view.getBigUint64(8, true))];
    const stateFile = await openSyncHandle(start.suspend.state, { create: true });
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
