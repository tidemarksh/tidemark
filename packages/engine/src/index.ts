// The engine's side in the page: its wasm module on each thread of a machine (its own memory, the guest's memory, the
// functions it imports), the code it translates compiled and put into its table, the threads that compile ahead, and
// the compiled modules handed to every processor's thread. A product (the machine: `@tidemarksh/runtime`) makes one
// `EngineThread` on each of its threads, gives the product's module the engine's exports as its "engine" imports,
// and connects the two (`connect`).

/** The size of one piece of the store of built modules. */
export const STORE_PIECE = 2 ** 30;

/** The ring of requests to the threads that compile translated code ahead of the processors (an Int32Array on a
 *  SharedArrayBuffer, `EngineShared.compile`): the number of requests written, the number taken, a word the compiling
 *  threads sleep on; then the entries, 8 words each: a stamp (the request's number + 1, once it is written), the piece
 *  of the store and the offset in it, the module's length, how many functions it has, the offset in the engine's
 *  memory of the word to set when they are compiled, the offset of the block to give the module
 *  (`tm_engine::host::CodeHost::precompile`). */
export const COMPILE = { WRITTEN: 0, TAKEN: 1, WAKE: 2, FIRST: 8, ENTRIES: 1024, WORDS: 8 + 1024 * 8 } as const;

/** How many threads compile translated code ahead of the processors. */
export const COMPILERS = 4;

/** The engine's words (an Int32Array on `EngineShared.words`): how many modules the threads that compile ahead have
 *  sent the processors' threads, and per such thread (`COMPILERS` words) how many of its modules they took. */
export const WORDS = { MODS: 0, ACKS: 1, COUNT: 1 + COMPILERS } as const;

/** The ring of places in the store that became free (`EngineShared.freed`, an Int32Array: the count written, then the
 *  places / 256): a processor's thread lets go of the modules it was sent for them. */
export const FREED_RING = 1 << 16;

/** What every thread's engine shares: the store of built modules (outside the engine's memory), the rings, the words. */
export interface EngineShared {
  store: SharedArrayBuffer[];
  compile: SharedArrayBuffer;
  freed: SharedArrayBuffer;
  words: SharedArrayBuffer;
}

/** The shared part of a machine's engine, with a store of `pieces` pieces. */
export function engineShared(pieces: number): EngineShared {
  return {
    store: Array.from({ length: pieces }, () => new SharedArrayBuffer(STORE_PIECE)),
    compile: new SharedArrayBuffer(COMPILE.WORDS * 4),
    freed: new SharedArrayBuffer((1 + FREED_RING) * 4),
    words: new SharedArrayBuffer(WORDS.COUNT * 4),
  };
}

/** The engine's memory (32-bit, shared). Pages its module asks for at the start: `--initial-memory` in `cargo xtask
 *  wasm`. */
export function engineMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 1024, maximum: 65536, shared: true });
}

/** A module a thread that compiles ahead made, sent to a processor's thread before its code is made: the compiling
 *  thread (`from`), the module's place and length in the store, and the fingerprint of its bytes. */
export interface ModMessage {
  from: number;
  at: number;
  len: number;
  a: number;
  b: number;
  mod: WebAssembly.Module;
}

/** Two 32-bit hashes of `len` bytes at `off` (a multiple of 4) of `buf`: whether a module was made of the bytes that
 *  are there now. */
export function fingerprint(buf: ArrayBufferLike, off: number, len: number): [number, number] {
  const w = new Uint32Array(buf, off, len >>> 2);
  let a = 0x811c9dc5 | 0;
  let b = 0x9e3779b9 | 0;
  for (let i = 0; i < w.length; i++) {
    const x = w[i];
    a = Math.imul(a ^ x, 0x01000193);
    b = (Math.imul(b, 31) + x + (b >>> 27)) | 0;
  }
  const tail = new Uint8Array(buf, off + (len & ~3), len & 3);
  for (let i = 0; i < tail.length; i++) {
    a = Math.imul(a ^ tail[i], 0x01000193);
    b = (Math.imul(b, 31) + tail[i]) | 0;
  }
  return [a, b];
}

/** A stack and a thread-local block in a module's memory, for one more thread. */
export interface ThreadRoom {
  stackTop: number;
  tls: number;
}

/** The stack of each thread other than the first, in each module. */
export const STACK_BYTES = 8 << 20;

/** Rooms for `n` threads in the module of `x` (its `tm_alloc`, its thread-local block's size). */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function rooms(x: Record<string, any>, n: number): ThreadRoom[] {
  const [tlsSize, tlsAlign] = [x.__tls_size.value as number, Math.max(x.__tls_align.value as number, 16)];
  return Array.from({ length: n }, () => {
    const stack = x.tm_alloc(STACK_BYTES) >>> 0;
    const raw = x.tm_alloc(tlsSize + tlsAlign) >>> 0;
    return { stackTop: stack + STACK_BYTES, tls: Math.ceil(raw / tlsAlign) * tlsAlign };
  });
}

/** Give the instance of `x` the room of a thread other than the first (the first uses the module's own). */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function enterRoom(x: Record<string, any>, room: ThreadRoom): void {
  x.__stack_pointer.value = room.stackTop - (room.stackTop % 16);
  x.__wasm_init_tls(room.tls);
}

/** What a module calls in place of a function on the guest's memory whose body was not given (`cargo xtask wasm`
 *  gives them all). */
export function guestUnreplaced(which: number): never {
  throw new Error(
    `the module's guest-memory function ${which} has no body (the module was not built by cargo xtask wasm)`,
  );
}

/** The engine's module on one thread. */
export class EngineThread {
  /** the engine's exports: the product's module imports them as "engine" */
  readonly exports: WebAssembly.Exports;
  /** the engine's module and its memory (for the machine's other threads) */
  readonly module: WebAssembly.Module;
  readonly memory: WebAssembly.Memory;
  private readonly x: Record<string, unknown>;
  private readonly table: WebAssembly.Table;
  private readonly unitImports: { env: WebAssembly.ModuleImports; rt: WebAssembly.ModuleImports };
  private readonly mods: MessagePort[];
  private readonly given = new Map<number, ModMessage>();
  private readonly words: Int32Array;
  private readonly freed: Int32Array;
  private tableBase = 0;
  private received = 0;
  private modsSeen = 0;
  private lastTurn = 0;
  private freedSeen = 0;
  private dropped = 0;
  private collectedAt = 0;
  private wake: (() => void) | null = null;
  private readonly own = new MessageChannel();

  /** The engine's module (`module`) on its memory and the guest's; `room`: this thread's (none: the first thread);
   *  `mods`: a processor's thread's ports from the threads that compile ahead; `log`: a line for the machine's log. */
  constructor(
    module: WebAssembly.Module,
    memory: WebAssembly.Memory,
    guest: WebAssembly.Memory,
    private readonly shared: EngineShared,
    room: ThreadRoom | null,
    mods: MessagePort[],
    private readonly log: (text: string) => void,
  ) {
    this.module = module;
    this.memory = memory;
    this.mods = mods;
    this.words = new Int32Array(shared.words);
    this.freed = new Int32Array(shared.freed);
    const instance = new WebAssembly.Instance(module, {
      env: { memory, guest, tm_guest_unreplaced: guestUnreplaced },
      host: this.host(),
    });
    this.exports = instance.exports;
    this.x = instance.exports as Record<string, unknown>;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    if (room !== null) enterRoom(this.x as Record<string, any>, room);
    this.table = this.x.__indirect_function_table as WebAssembly.Table;
    // the runtime functions translated code imports, by name: the module's exports rt_<name>
    const rt: WebAssembly.ModuleImports = Object.fromEntries(
      Object.entries(instance.exports)
        .filter(([name, f]) => name.startsWith("rt_") && typeof f === "function")
        .map(([name, f]) => [name.slice(3), f as WebAssembly.ImportValue]),
    );
    this.unitImports = { env: { memory, guest, table: this.table }, rt };
    // (a processor's thread: the modules the threads that compile ahead sent it, by their place in the store, kept
    // until it installs one or the place is freed)
    for (const port of mods) {
      port.onmessage = (event: MessageEvent<ModMessage>) => {
        this.received++;
        this.given.set(event.data.at, event.data);
        Atomics.add(this.words, WORDS.ACKS + event.data.from, 1);
        Atomics.notify(this.words, WORDS.ACKS + event.data.from);
      };
    }
    this.own.port1.onmessage = () => {
      const w = this.wake;
      this.wake = null;
      w?.();
    };
  }

  /** Rooms in the engine's memory for `n` more threads (the first thread's engine). */
  rooms(n: number): ThreadRoom[] {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    return rooms(this.x as Record<string, any>, n);
  }

  /** Put the product's answers to the engine's questions into the engine's table (in the order the engine lists
   *  them), before the region of translated code. */
  connect(product: WebAssembly.Exports): void {
    const at = (this.x.tm_machine_calls as () => number)() >>> 0;
    const len = (this.x.tm_machine_calls_len as () => number)() >>> 0;
    const names = new TextDecoder()
      .decode(new Uint8Array(this.memory.buffer, at, len).slice())
      .split("\0")
      .filter((name) => name !== "");
    const base = this.table.length;
    this.table.grow(names.length);
    for (const [k, name] of names.entries()) {
      const f = product[name];
      if (typeof f !== "function") throw new Error(`the product's module has no ${name}`);
      this.table.set(base + k, f);
    }
    (this.x.tm_machine_base as (base: number) => void)(base);
    this.tableBase = this.table.length;
  }

  /** After a processor's run gave the thread back (modules were sent to it): turns of the event loop take the
   *  messages (a message to itself comes after those already queued; the ports are separate queues, and a turn need
   *  not empty them: turns until all those sent by now have come, 20 ms at most), and the modules of freed places are
   *  let go. */
  async takeSent(): Promise<void> {
    const sent = Atomics.load(this.words, WORDS.MODS);
    const until = performance.now() + 20;
    do {
      await new Promise<void>((resolve) => {
        this.wake = resolve;
        this.own.port2.postMessage(0);
      });
    } while (this.received < sent && performance.now() < until);
    this.dropFreed();
    this.modsSeen = sent;
    this.lastTurn = performance.now();
  }

  /** This thread is done with the engine. */
  close(): void {
    this.own.port1.close();
  }

  // Modules of places that became free are let go (the last 64 freed are left: their entries may not be written
  // yet). Every 2,000 let go, the collector is made to run: a thread that is sent its modules before their code exists
  // hardly ever collects by itself, and what it let go would stay, its bytes and its code.
  private dropFreed(): void {
    const end = Atomics.load(this.freed, 0) - 64;
    if (end - this.freedSeen > FREED_RING - 64) {
      this.given.clear();
      this.freedSeen = end;
    }
    for (; this.freedSeen < end; this.freedSeen++) {
      if (this.given.delete(Atomics.load(this.freed, 1 + (this.freedSeen & (FREED_RING - 1))) * 256)) this.dropped++;
    }
    if (this.dropped - this.collectedAt >= 2000) {
      this.collectedAt = this.dropped;
      // (array buffers nobody uses, 512 MiB in all, never touched: no memory behind them)
      for (let i = 0; i < 16; i++) new ArrayBuffer(32 * 2 ** 20);
    }
  }

  /** The module of the `len` bytes at `at` in the store: the one this thread was sent or made before, if the bytes are
   *  still those it was made of; else made here from a copy of the bytes (which cannot change under the compiler). */
  private moduleAt(at: number, len: number): WebAssembly.Module {
    const got = this.given.get(at);
    if (got !== undefined) {
      if (got.len === len) {
        const [a, b] = fingerprint(this.shared.store[Math.floor(at / STORE_PIECE)], at % STORE_PIECE, len);
        if (a === got.a && b === got.b) return got.mod;
      }
      this.given.delete(at);
    }
    const code = this.piece(at, len).slice();
    const mod = new WebAssembly.Module(code);
    if (this.mods.length !== 0) {
      const [a, b] = fingerprint(code.buffer, 0, len);
      this.given.set(at, { from: -1, at, len, a, b, mod });
    }
    return mod;
  }

  private piece(at: number, len: number): Uint8Array {
    return new Uint8Array(this.shared.store[Math.floor(at / STORE_PIECE)], at % STORE_PIECE, len);
  }

  // (the buffer object changes when the memory grows: it is taken at every use; a wasm i32 arrives signed)
  private bytes(ptr: number, len: number): Uint8Array {
    return new Uint8Array(this.memory.buffer, ptr >>> 0, len);
  }

  // every index of the region holds a function: the stub until a unit is installed
  private ensure(index: number): void {
    if (index >= this.table.length)
      this.table.grow(Math.max(index + 1 - this.table.length, 4096), this.x.tm_stub as never);
  }

  private host(): WebAssembly.ModuleImports {
    const ring = () => new Int32Array(this.shared.compile);
    return {
      // translated code: compiled here, synchronously, and put into this instance's own function table
      host_table_base: () => this.tableBase,
      host_set_base: (at: number) => {
        this.unitImports.env.ctx = new WebAssembly.Global({ value: "i32", mutable: false }, at);
      },
      host_store_bytes: () => this.shared.store.length * STORE_PIECE,
      host_store_put: (at: number, ptr: number, len: number) => {
        this.piece(at, len).set(this.bytes(ptr, len));
      },
      host_install: (index: number, at: number, len: number) => {
        try {
          const unit = new WebAssembly.Instance(this.moduleAt(at, len), this.unitImports);
          this.ensure(index);
          this.table.set(index, unit.exports.f);
          return 1;
        } catch (error) {
          this.log(`a translated module was rejected: ${String(error)}`);
          return 0;
        }
      },
      // one module of several units: its functions f<k> go into the table indices of the pairs
      host_install_fns: (pairs: number, count: number, at: number, len: number) => {
        try {
          const unit = new WebAssembly.Instance(this.moduleAt(at, len), this.unitImports);
          const p = new Uint32Array(this.memory.buffer, pairs >>> 0, 2 * count);
          for (let i = 0; i < count; i++) {
            this.ensure(p[2 * i]);
            this.table.set(p[2 * i], unit.exports["f" + p[2 * i + 1]]);
          }
          return 1;
        } catch (error) {
          this.log(`a translated module was rejected: ${String(error)}`);
          return 0;
        }
      },
      // a module for the threads that compile ahead (0: the ring is full)
      host_precompile: (at: number, len: number, fns: number, flag: number, ctx: number) => {
        const r = ring();
        if (Atomics.load(r, COMPILE.WRITTEN) - Atomics.load(r, COMPILE.TAKEN) >= COMPILE.ENTRIES - 8) return 0;
        const seq = Atomics.add(r, COMPILE.WRITTEN, 1);
        const e = COMPILE.FIRST + (seq % COMPILE.ENTRIES) * 8;
        r[e + 1] = Math.floor(at / STORE_PIECE);
        r[e + 2] = at % STORE_PIECE;
        r[e + 3] = len;
        r[e + 4] = fns;
        r[e + 5] = flag;
        r[e + 6] = ctx;
        Atomics.store(r, e, seq + 1);
        Atomics.add(r, COMPILE.WAKE, 1);
        Atomics.notify(r, COMPILE.WAKE, 1);
        return 1;
      },
      // modules were sent to this thread since it last went back to its event loop (at most every 0.2 ms): the
      // processor's run returns, the messages are taken (`takeSent`), and it is called again
      host_inbox: () =>
        this.mods.length !== 0 &&
        Atomics.load(this.words, WORDS.MODS) !== this.modsSeen &&
        performance.now() - this.lastTurn >= 0.2
          ? 1
          : 0,
      host_store_freed: (at: number) => {
        const n = Atomics.add(this.freed, 0, 1);
        Atomics.store(this.freed, 1 + (n & (FREED_RING - 1)), at / 256);
      },
      host_ensure: (index: number) => this.ensure(index),
      host_clear: (index: number) => {
        this.ensure(index);
        this.table.set(index, this.x.tm_stub as never);
      },
    };
  }
}

/** What a thread that compiles ahead is given. */
export interface CompilerStart {
  /** which of the threads that compile ahead it is */
  n: number;
  /** the engine's memory and the guest's */
  memory: WebAssembly.Memory;
  guest: WebAssembly.Memory;
  shared: EngineShared;
  /** a port to each processor's thread, to send it the modules made here */
  mods: MessagePort[];
}

/** A thread that compiles ahead: it takes a module of translated units from the ring, makes it, and calls each of its
 *  functions once with a block in which a unit returns at once (the block's attention word is set): the call makes the
 *  browser's engine compile the function's first-tier code, which it keeps for a module's bytes for every thread of
 *  the page. Then it sets the word the processor's thread looks at. */
export function compileAhead(start: CompilerStart, log: (text: string) => void): never {
  const ring = new Int32Array(start.shared.compile);
  const words = new Int32Array(start.shared.words);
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
      const code = new Uint8Array(start.shared.store[piece], off, len).slice();
      const mod = new WebAssembly.Module(code);
      // The module goes to every processor's thread before its code is made, and this thread waits (3 ms at most)
      // until they have taken it. The browser counts against a thread, as memory held outside its heap, the size of
      // the code a module has when the thread gets the module: made on each thread, or sent once compiled, that count
      // grows by the code of every module, and past about 8 GB in a thread its collector runs every few megabytes.
      if (start.mods.length !== 0) {
        const [a, b] = fingerprint(code.buffer, 0, len);
        const message: ModMessage = { from: start.n, at: piece * STORE_PIECE + off, len, a, b, mod };
        const before = Atomics.load(words, WORDS.ACKS + start.n);
        for (const port of start.mods) port.postMessage(message);
        Atomics.add(words, WORDS.MODS, 1);
        const until = performance.now() + 3;
        for (;;) {
          const now = Atomics.load(words, WORDS.ACKS + start.n);
          const left = until - performance.now();
          if (now - before >= start.mods.length || left <= 0) break;
          Atomics.wait(words, WORDS.ACKS + start.n, now, left);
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
      log(`compiling ahead failed: ${String(error)}`);
    }
    Atomics.store(new Int32Array(start.memory.buffer), flag >>> 2, 1);
  }
}
