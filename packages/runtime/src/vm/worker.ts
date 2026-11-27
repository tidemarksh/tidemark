// A thread of a running machine. Every thread instantiates the VM's wasm module on the two shared memories (the VM's,
// 32-bit, and the guest's, 64-bit) and gives it its imports. The first builds the machine and runs processor 0; the others run a processor each, look at the
// devices every millisecond, or serve the disk (the one thread that opens the disk image's file). Console output,
// logs and the end are posted to the page.

import {
  COMPILE,
  FREED_RING,
  type ModMessage,
  fingerprint,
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
  STORE_PIECE,
  type ThreadRoom,
  type ThreadStart,
  type VmMessage,
} from "./shared.ts";
import { runNetwork } from "./net-thread.ts";
import { readMemory, readWhole, writeMemory, writeWhole } from "./saved-state.ts";
import { type SyncAccessHandle, openSyncHandle, storageImports } from "./storage.ts";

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

/** The stack of each thread other than the first. */
const STACK_BYTES = 8 << 20;
/** Pages the module asks for at the start (`--initial-memory` in `cargo xtask wasm`). */
const INITIAL_PAGES = 1024;
/** A VirGL GPU's machine: the memory from the start up to the end of the OpenGL renderer's room ([64 MiB, 256 MiB)),
 *  and with the guest's Vulkan up to the end of the Vulkan renderer's ([256 MiB, 512 MiB)). */
const VIRGL_PAGES = 4096;
const VULKAN_PAGES = 8192;
/** The start of the renderer's room: the module's allocator must not reach it. */
const VIRGL_BASE = 64 << 20;

/** A thread that compiles ahead: it takes a module of translated units from the ring, makes it, and calls each of its
 *  functions once with a block in which a unit returns at once (the block's attention word is set): the call makes the
 *  browser's engine compile the function's first-tier code, which it keeps for a module's bytes for every thread of
 *  the page. Then it sets the word the processor's thread looks at. */
function compileAhead(start: CompilerStart): never {
  const ring = new Int32Array(start.compile);
  const ctl = new Int32Array(start.ctl);
  const table = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
  // (the runtime functions a module imports are never called here: a unit returns at once, the block's attention
  // word being set; each is given a function that does nothing)
  const none = () => 0;
  const standIns = (mod: WebAssembly.Module) =>
    Object.fromEntries(
      WebAssembly.Module.imports(mod)
        .filter((i) => i.module === "rt")
        .map((i) => [i.name, none]),
    );
  // (the modules are kept a while: the browser keeps their code while some thread holds the module)
  const kept: WebAssembly.Module[] = [];
  for (;;) {
    const wake = Atomics.load(ring, COMPILE.WAKE);
    const seq = Atomics.load(ring, COMPILE.TAKEN);
    if (seq === Atomics.load(ring, COMPILE.WRITTEN)) {
      Atomics.wait(ring, COMPILE.WAKE, wake);
      continue;
    }
    if (Atomics.compareExchange(ring, COMPILE.TAKEN, seq, seq + 1) !== seq) continue;
    const e = COMPILE.FIRST + (seq % COMPILE.ENTRIES) * 8;
    while (Atomics.load(ring, e) !== seq + 1) {
      // (the writer is between taking the number and writing the entry)
    }
    const [piece, off, len, fns, flag, ctx] = [
      ring[e + 1],
      ring[e + 2],
      ring[e + 3],
      ring[e + 4],
      ring[e + 5] >>> 0,
      ring[e + 6],
    ];
    try {
      const code = new Uint8Array(start.store[piece], off, len).slice();
      const mod = new WebAssembly.Module(code);
      // The module goes to every processor's thread before its code is made, and this thread waits (3 ms at most)
      // until they have taken it. The browser counts against a thread, as memory held outside its heap, the size of
      // the code a module has when the thread gets the module: made on each thread, or sent once compiled, that count
      // grows by the code of every module, and past about 8 GB in a thread its collector runs every few megabytes.
      if (start.mods.length !== 0) {
        const [a, b] = fingerprint(code.buffer, 0, len);
        const message: ModMessage = { from: start.n, at: piece * STORE_PIECE + off, len, a, b, mod };
        const before = Atomics.load(ctl, CTL.ACKS + start.n);
        for (const port of start.mods) port.postMessage(message);
        Atomics.add(ctl, CTL.MODS, 1);
        const until = performance.now() + 3;
        for (;;) {
          const now = Atomics.load(ctl, CTL.ACKS + start.n);
          const left = until - performance.now();
          if (now - before >= start.mods.length || left <= 0) break;
          Atomics.wait(ctl, CTL.ACKS + start.n, now, left);
        }
      }
      const unit = new WebAssembly.Instance(mod, {
        env: {
          memory: start.memory,
          guest: start.guest,
          table,
          ctx: new WebAssembly.Global({ value: "i32", mutable: false }, ctx),
        },
        rt: standIns(mod),
      });
      for (let k = 0; k < fns; k++) (unit.exports["f" + k] as () => number)();
      kept.push(mod);
      // (the processors' threads hold the modules sent to them)
      if (kept.length > (start.mods.length !== 0 ? 64 : 2048)) kept.splice(0, kept.length >> 1);
    } catch (error) {
      post({ type: "log", text: `compiling ahead failed: ${String(error)}` });
    }
    Atomics.store(new Int32Array(start.memory.buffer), flag >>> 2, 1);
  }
}

scope.onmessage = async (event: MessageEvent<FirstStart | ThreadStart | CompilerStart>) => {
  const start = event.data;
  if (start.role === "compiler") compileAhead(start);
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
        new WebAssembly.Memory({
          initial: start.screen !== "virgl" ? INITIAL_PAGES : start.vulkan ? VULKAN_PAGES : VIRGL_PAGES,
          maximum: 65536,
          shared: true,
        })
      : start.memory;
  // the guest's memory: the store of guest RAM (the module grows it to the machine's size when it builds it)
  const guest = start.role === "first" ? guestMemory(start.ramMib) : start.guest;
  const module = start.role === "first" ? new WebAssembly.Module(start.wasm as BufferSource) : start.module;
  // The buffer object changes when the memory grows: it is taken at every use. (A wasm i32 arrives signed: addresses
  // above 2 GiB are negative until made unsigned.)
  const bytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr >>> 0, len);
  const text = (ptr: number, len: number) => new TextDecoder().decode(bytes(ptr, len).slice());
  const piece = (buffers: SharedArrayBuffer[], at: number, len: number) =>
    new Uint8Array(buffers[Math.floor(at / STORE_PIECE)], at % STORE_PIECE, len);

  let table!: WebAssembly.Table;
  let tableBase = 0;
  let stub: unknown;
  let unitImports!: WebAssembly.Imports;
  // every index of the region holds a function: the stub until a unit is installed
  const ensure = (index: number) => {
    if (index >= table.length) table.grow(Math.max(index + 1 - table.length, 4096), stub);
  };
  const put = (index: number, f: unknown) => table.set(index, f);

  // A processor's thread: the modules the threads that compile ahead sent it, by their place in the store, kept until
  // it installs one (in a Rust build a processor takes most of the others' recipes sooner or later) or the place is
  // freed. Messages arrive only between two calls into the module: the run gives the thread back when some are due.
  const mods = start.role === "first" || start.role === "cpu" ? start.mods : [];
  const given = new Map<number, ModMessage>();
  let received = 0;
  for (const port of mods) {
    port.onmessage = (event: MessageEvent<ModMessage>) => {
      received++;
      given.set(event.data.at, event.data);
      Atomics.add(ctl, CTL.ACKS + event.data.from, 1);
      Atomics.notify(ctl, CTL.ACKS + event.data.from);
    };
  }
  let modsSeen = 0;
  let lastTurn = 0;
  // Modules of places that became free are let go (the last 64 freed are left: their entries may not be written
  // yet). Every 2,000 let go, the collector is made to run: a thread that is sent its modules before their code
  // exists hardly ever collects by itself, and what it let go would stay, its bytes and its code.
  const freed = new Int32Array(start.freed);
  let freedSeen = 0;
  let dropped = 0;
  let collectedAt = 0;
  const dropFreed = () => {
    const end = Atomics.load(freed, 0) - 64;
    if (end - freedSeen > FREED_RING - 64) {
      given.clear();
      freedSeen = end;
    }
    for (; freedSeen < end; freedSeen++) {
      if (given.delete(Atomics.load(freed, 1 + (freedSeen & (FREED_RING - 1))) * 256)) dropped++;
    }
    if (dropped - collectedAt >= 2000) {
      collectedAt = dropped;
      // (array buffers nobody uses, 512 MiB in all, never touched: no memory behind them)
      for (let i = 0; i < 16; i++) new ArrayBuffer(32 * 2 ** 20);
    }
  };
  /** The module of the `len` bytes at `at` in the store: the one this thread was sent or made before, if the bytes
   *  are still those it was made of; else made here from a copy of the bytes (which cannot change under the
   *  compiler). */
  const moduleAt = (at: number, len: number): WebAssembly.Module => {
    const got = given.get(at);
    if (got !== undefined) {
      if (got.len === len) {
        const [a, b] = fingerprint(start.store[Math.floor(at / STORE_PIECE)], at % STORE_PIECE, len);
        if (a === got.a && b === got.b) return got.mod;
      }
      given.delete(at);
    }
    const code = piece(start.store, at, len).slice();
    const mod = new WebAssembly.Module(code);
    if (mods.length !== 0) {
      const [a, b] = fingerprint(code.buffer, 0, len);
      given.set(at, { from: -1, at, len, a, b, mod });
    }
    return mod;
  };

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
    host_random: () => crypto.getRandomValues(new Uint32Array(1))[0],
    // (a network card sent frames: the network thread waits on this word)
    host_notify: (ptr: number) => Atomics.notify(new Int32Array(memory.buffer), (ptr >>> 0) / 4),
    ...storageImports(files, bytes, (error) => post({ type: "log", text: `disk: ${String(error)}` })),
    host_log: (ptr: number, len: number) => post({ type: "log", text: text(ptr, len) }),
    // whether the guest's Vulkan is offered (its renderer then runs in the GPU worker on this memory)
    host_vulkan: () => (start.vulkan ? 1 : 0),
    // Translated code: compiled here, synchronously, and put into this instance's own function table.
    host_table_base: () => tableBase,
    host_set_base: (at: number) => {
      (unitImports.env as Record<string, unknown>).ctx = new WebAssembly.Global({ value: "i32", mutable: false }, at);
    },
    host_store_bytes: () => start.store.length * STORE_PIECE,
    host_store_put: (at: number, ptr: number, len: number) => {
      piece(start.store, at, len).set(bytes(ptr, len));
    },
    host_install: (index: number, at: number, len: number) => {
      try {
        const unit = new WebAssembly.Instance(moduleAt(at, len), unitImports);
        ensure(index);
        put(index, unit.exports.f);
        return 1;
      } catch (error) {
        post({ type: "log", text: `a translated module was rejected: ${String(error)}` });
        return 0;
      }
    },
    // one module of several units: its functions f<k> go into the table indices of the pairs
    host_install_fns: (pairs: number, count: number, at: number, len: number) => {
      try {
        const unit = new WebAssembly.Instance(moduleAt(at, len), unitImports);
        const p = new Uint32Array(memory.buffer, pairs >>> 0, 2 * count);
        for (let i = 0; i < count; i++) {
          ensure(p[2 * i]);
          put(p[2 * i], unit.exports["f" + p[2 * i + 1]]);
        }
        return 1;
      } catch (error) {
        post({ type: "log", text: `a translated module was rejected: ${String(error)}` });
        return 0;
      }
    },
    // a module for the threads that compile ahead (0: the ring is full)
    host_precompile: (at: number, len: number, fns: number, flag: number, ctx: number) => {
      const ring = new Int32Array(start.compile);
      if (Atomics.load(ring, COMPILE.WRITTEN) - Atomics.load(ring, COMPILE.TAKEN) >= COMPILE.ENTRIES - 8) return 0;
      const seq = Atomics.add(ring, COMPILE.WRITTEN, 1);
      const e = COMPILE.FIRST + (seq % COMPILE.ENTRIES) * 8;
      ring[e + 1] = Math.floor(at / STORE_PIECE);
      ring[e + 2] = at % STORE_PIECE;
      ring[e + 3] = len;
      ring[e + 4] = fns;
      ring[e + 5] = flag;
      ring[e + 6] = ctx;
      Atomics.store(ring, e, seq + 1);
      Atomics.add(ring, COMPILE.WAKE, 1);
      Atomics.notify(ring, COMPILE.WAKE, 1);
      return 1;
    },
    // modules were sent to this thread since it last went back to its event loop (at most every 0.2 ms): the
    // processor's run returns, the messages are taken, and it is called again
    host_inbox: () =>
      mods.length !== 0 && Atomics.load(ctl, CTL.MODS) !== modsSeen && performance.now() - lastTurn >= 0.2 ? 1 : 0,
    host_store_freed: (at: number) => {
      const n = Atomics.add(freed, 0, 1);
      Atomics.store(freed, 1 + (n & (FREED_RING - 1)), at / 256);
    },
    host_ensure: (index: number) => ensure(index),
    host_clear: (index: number) => {
      ensure(index);
      put(index, stub);
    },
  };

  const instance = new WebAssembly.Instance(module, { env: { memory, guest, tm_guest_unreplaced }, host });
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const x = instance.exports as Record<string, any>;
  if (start.role !== "first") {
    // this thread's own stack and thread-local block (the first thread uses the module's)
    x.__stack_pointer.value = start.stackTop - (start.stackTop % 16);
    x.__wasm_init_tls(start.tls);
  }
  table = x.__indirect_function_table;
  stub = x.tm_stub;
  tableBase = table.length;
  // the runtime functions translated code imports, by name: the module's exports with the machine kind's prefix
  const prefix = start.runtime;
  const rt: WebAssembly.ModuleImports = Object.fromEntries(
    Object.entries(instance.exports)
      .filter(([name, f]) => name.startsWith(prefix) && typeof f === "function")
      .map(([name, f]) => [name.slice(prefix.length), f as WebAssembly.ImportValue]),
  );
  unitImports = { env: { memory, guest, table }, rt };

  // A processor runs until the machine stops. Whenever its run returns because modules were sent to this thread,
  // turns of the event loop take the messages (a message to itself comes after those already queued; the ports are
  // separate queues, and a turn need not empty them: turns until all those sent by now have come, 20 ms at most).
  const own = new MessageChannel();
  let wake: (() => void) | null = null;
  own.port1.onmessage = () => {
    const w = wake;
    wake = null;
    w?.();
  };
  const turn = () =>
    new Promise<void>((resolve) => {
      wake = resolve;
      own.port2.postMessage(0);
    });
  const runCpu = async (k: number) => {
    while (x.tm_run_cpu(k) === 1) {
      const sent = Atomics.load(ctl, CTL.MODS);
      const until = performance.now() + 20;
      do {
        await turn();
      } while (received < sent && performance.now() < until);
      dropFreed();
      modsSeen = sent;
      lastTurn = performance.now();
    }
    own.port1.close();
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
    // (for as long as the machine runs; at once for an engine that translates on the processors' threads)
    x.tm_translate();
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
    const ptr = x.tm_alloc(data.length) >>> 0;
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
        readMemory(file, new Uint8Array(guest.buffer, at, len));
      } finally {
        file.close();
      }
      const stateFile = await openSyncHandle(first.suspend.state);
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
  // room for the other processors' threads, the device thread, the disk thread, the network thread
  const [tlsSize, tlsAlign] = [x.__tls_size.value as number, Math.max(x.__tls_align.value as number, 16)];
  const rooms: ThreadRoom[] = [];
  const filesThread =
    first.disks.length > 0 || first.cds.some((cd) => cd !== null) || first.vars !== null || first.seed.length > 0;
  const netThread = first.nics.length > 0;
  // (and the thread the engine translates on)
  for (let n = 0; n < first.cpus + (filesThread ? 1 : 0) + (netThread ? 1 : 0) + 1; n++) {
    const stack = x.tm_alloc(STACK_BYTES) >>> 0;
    const raw = x.tm_alloc(tlsSize + tlsAlign) >>> 0;
    rooms.push({ stackTop: stack + STACK_BYTES, tls: Math.ceil(raw / tlsAlign) * tlsAlign });
  }
  if (first.screen) {
    post({
      type: "display",
      at: x.tm_display() >>> 0,
      gpu: x.tm_gpu_link() >>> 0,
      vulkan: x.tm_gpu_vulkan_link() >>> 0,
    });
  }
  post({ type: "threads", module, memory, guest, rooms });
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

/** What the module calls in place of a function on the guest's memory whose body was not given (`cargo xtask wasm`
 *  gives every one its body): never, in a module built as it should be. */
function tm_guest_unreplaced(which: number): never {
  throw new Error(
    `the module's guest-memory function ${which} has no body (the module was not built by cargo xtask wasm)`,
  );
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
    const [at, len] = backing(x, memory);
    const file = await openSyncHandle(start.suspend.memory, { create: true });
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
