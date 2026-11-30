// The engine's side in the page: its wasm module on each thread of a machine (its own memory, the guest's memory, the
// functions it imports), the code it translates compiled and put into its table, the threads that compile ahead, and
// the compiled modules handed to every processor's thread. A product (`@tidemarksh/system`, `@tidemarksh/user`) makes one
// `EngineThread` on each of its threads, gives the product's module the engine's exports as its "engine" imports,
// and connects the two (`connect`).

/** The size of one piece of the store of built modules. */
export const STORE_PIECE = 2 ** 30;

/** A processor's bytes of the place the engine shares with the product, after the store (`tm_engine_api::shared::BYTES`):
 *  the state bytes, an exit's details, a call's words. */
export const SHARED_BYTES = 4096;

/** The ring of requests to the threads that compile translated code ahead of the processors (an Int32Array on a
 *  SharedArrayBuffer, `EngineShared.compile`): the number of requests written, the number taken, a word the compiling
 *  threads sleep on; then the entries, `ENTRY` words each: a stamp (the request's number + 1, once it is written), the
 *  piece of the store and the offset in it, the module's length, how many functions it has, the offset in the
 *  engine's memory of the word to set when they are compiled, the offset of the block to give the module, the
 *  module's mark (its word and generation: `tm_engine::host::Mark`) (`tm_engine::host::CodeHost::precompile`). */
export const COMPILE = {
  WRITTEN: 0,
  TAKEN: 1,
  WAKE: 2,
  FIRST: 8,
  ENTRIES: 1024,
  ENTRY: 9,
  WORDS: 8 + 1024 * 9,
} as const;

/** How many threads compile translated code ahead of the processors. */
export const COMPILERS = 4;

/** The engine's words (an Int32Array on `EngineShared.words`): how many modules the threads that compile ahead have
 *  sent the processors' threads, and per such thread (`COMPILERS` words) how many of its modules they took. */
export const WORDS = { MODS: 0, ACKS: 1, COUNT: 1 + COMPILERS } as const;

/** What every thread's engine shares: the store of built modules (outside the engine's memory), the rings, the words. */
export interface EngineShared {
  store: SharedArrayBuffer[];
  compile: SharedArrayBuffer;
  words: SharedArrayBuffer;
}

/** How much a piece of the store grows by at a time. */
const STORE_GROWTH = 16 << 20;

/** The shared part of a machine's engine, with a store of `pieces` pieces. A piece starts empty and grows as modules
 *  are put in it (`host_store_put`): the browser commits memory as a buffer grows, not for its largest size. (Measured
 *  2026-11-29 on Windows, Omarchy on 2 processors after an hour: the tab had 10.9 GB committed and 3.1 GB in its working
 *  set; the store's 3 GiB were committed while modules took 32 MiB of it.) */
export function engineShared(pieces: number): EngineShared {
  return {
    store: Array.from({ length: pieces }, () => new SharedArrayBuffer(0, { maxByteLength: STORE_PIECE })),
    compile: new SharedArrayBuffer(COMPILE.WORDS * 4),
    words: new SharedArrayBuffer(WORDS.COUNT * 4),
  };
}

/** The engine's memory (32-bit, shared). Pages its module asks for at the start: `--initial-memory` in `cargo xtask
 *  wasm`. */
export function engineMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 1024, maximum: 65536, shared: true });
}

/** A module a thread that compiles ahead made, sent to a processor's thread before its code is made: the compiling
 *  thread (`from`) and the module's mark (`tm_engine::host::Mark`). */
export interface ModMessage {
  from: number;
  word: number;
  generation: number;
  mod: WebAssembly.Module;
}

/** Whether the module of a mark lives: its word holds its generation (above 8 bits that count the threads holding it). */
function lives(memory: WebAssembly.Memory, word: number, generation: number): boolean {
  return Atomics.load(new Int32Array(memory.buffer), word >>> 2) >>> 8 === generation;
}

/** The module of the mark lives, and not every one of the `cpus` processors' threads holds it compiled: its bytes are
 *  still in the store (the engine frees their room once every thread holds it: `World::free_handed`). */
function needed(memory: WebAssembly.Memory, word: number, generation: number, cpus: number): boolean {
  const mark = Atomics.load(new Int32Array(memory.buffer), word >>> 2);
  return mark >>> 8 === generation && (cpus === 0 || (mark & 0xff) < cpus);
}

/** Makes this thread's collector run while modules it let go have not been collected. V8 starts a collection only for
 *  an allocation about as large as the memory outside its heap the thread already holds (unkernel found it: its
 *  `js/core/jit.ts`), and a thread of a machine holds the guest's memory, the store of built modules and the engine's
 *  memory, gigabytes: what it lets go stays, the bytes and the machine code. So it counts the modules collected (a
 *  finalizer on each) and, while too many it let go are not, allocates a buffer on every compile and every letting go,
 *  twice as large whenever a while passes without a collection, and detaches it at once (never touched: it costs
 *  address space only for that moment). */
class Collector {
  private readonly finalizers = new FinalizationRegistry<number>(() => this.collected++);
  private released = 0;
  private collected = 0;
  private prompts = 0;
  private bytes = 64 * 2 ** 20;
  private checkedAt = 0;
  private checkedCollected = 0;
  private promptedAt = 0;
  private saidAt = 0;

  constructor(
    private readonly who: string,
    private readonly log: (text: string) => void,
  ) {}

  /** A module this thread holds. */
  hold(mod: WebAssembly.Module): void {
    this.finalizers.register(mod, 0);
  }

  /** This thread let go of `n` of them. */
  letGo(n: number): void {
    this.released += n;
  }

  /** Every minute, what this thread let go and what was collected (and `holds`: the modules it holds), for the
   *  log. */
  say(holds = 0): void {
    const now = performance.now();
    if (now - this.saidAt < 60000) return;
    this.saidAt = now;
    this.log(
      `${new Date().toISOString().slice(11, 19)} engine: ${this.who} let go ${this.released} modules, ${this.collected} collected, ${this.prompts} prompts (now ${this.bytes / 2 ** 20} MiB), holds ${holds}`,
    );
  }

  /** A collection is made to come while 256 or more let go are not collected. */
  prompt(): void {
    if (this.released - this.collected < 256) return;
    const now = performance.now();
    if (this.collected !== this.checkedCollected) {
      this.checkedCollected = this.collected;
      this.checkedAt = now;
    } else if (now - this.checkedAt >= 250) {
      if (this.checkedAt > 0 && this.bytes < 2 ** 34) this.bytes *= 2;
      this.checkedAt = now;
    }
    // (at the largest size with nothing seen collected, once every 5 s at most: in Node.js a processor's thread that
    // gets turns only from its idle CPU (the kernel's idle look) does not run the finalizers that count what was
    // collected, and prompted a collection on every turn for as long as the machine lived)
    if (this.bytes >= 2 ** 34 && now - this.promptedAt < 5000) return;
    this.promptedAt = now;
    try {
      (new ArrayBuffer(this.bytes) as ArrayBuffer & { transfer?(length: number): ArrayBuffer }).transfer?.(0);
      this.prompts++;
    } catch {
      // (no room for it: smaller next time)
      if (this.bytes > 2 ** 20) this.bytes /= 2;
    }
  }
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
  private readonly given = new Map<number, { generation: number; mod: WebAssembly.Module }>();
  private readonly words: Int32Array;
  private sweptAt = 0;
  private tableBase = 0;
  private received = 0;
  private modsSeen = 0;
  private lastTurn = 0;
  private readonly collector: Collector;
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
    this.collector = new Collector(mods.length !== 0 ? "a processor's thread" : "a thread", log);
    this.words = new Int32Array(shared.words);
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
    // (a processor's thread: the modules the threads that compile ahead sent it, by their marks, kept while they
    // live)
    for (const port of mods) {
      port.onmessage = (event: MessageEvent<ModMessage>) => {
        this.received++;
        this.collector.hold(event.data.mod);
        if (!this.keep(event.data.word, event.data.generation, event.data.mod)) this.collector.letGo(1);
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
   *  not empty them: turns until all those sent by now have come, 20 ms at most), and the modules that are gone are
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
    this.dropGone();
    this.collector.say(this.given.size);
    this.modsSeen = sent;
    this.lastTurn = performance.now();
  }

  /** This thread is done with the engine. */
  close(): void {
    this.own.port1.close();
  }

  /** Hold the module of a mark compiled, counted in its word (once: false if this thread holds it already, or it is
   *  gone). Every processor's thread counted there, the module's bytes are no longer kept in the store. */
  private keep(word: number, generation: number, mod: WebAssembly.Module): boolean {
    if (this.given.get(word)?.generation === generation) return false;
    const words = new Int32Array(this.memory.buffer);
    for (;;) {
      const w = Atomics.load(words, word >>> 2);
      if (w >>> 8 !== generation) return false;
      if (Atomics.compareExchange(words, word >>> 2, w, w + 1) === w) break;
    }
    if (this.given.has(word)) this.collector.letGo(1);
    this.given.set(word, { generation, mod });
    return true;
  }

  // Every second at most: the modules that are gone are let go, and collected (`Collector`).
  private dropGone(): void {
    const now = performance.now();
    if (now - this.sweptAt < 1000) return;
    this.sweptAt = now;
    for (const [word, held] of this.given) {
      if (!lives(this.memory, word, held.generation)) {
        this.given.delete(word);
        this.collector.letGo(1);
      }
    }
    this.collector.prompt();
  }

  /** The module of the `len` bytes at `at` in the store (`word`, `generation`: its mark): the one this thread holds,
   *  else made here from a copy of the bytes (which cannot change under the compiler); a processor's thread then
   *  holds it. */
  private moduleAt(at: number, len: number, word: number, generation: number): WebAssembly.Module {
    const got = this.given.get(word);
    if (word !== 0 && got?.generation === generation) return got.mod;
    const mod = new WebAssembly.Module(this.piece(at, len).slice());
    this.collector.hold(mod);
    this.collector.prompt();
    if (word !== 0 && this.mods.length !== 0) this.keep(word, generation, mod);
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
        // (several threads put modules: a piece another grew past what this one needs is long enough)
        const piece = this.shared.store[Math.floor(at / STORE_PIECE)];
        const end = (at % STORE_PIECE) + len;
        while (piece.byteLength < end) {
          try {
            piece.grow(Math.min(STORE_PIECE, Math.ceil(end / STORE_GROWTH) * STORE_GROWTH));
          } catch {
            // grown by another thread meanwhile, past what this one asked for
          }
        }
        this.piece(at, len).set(this.bytes(ptr, len));
      },
      host_install: (index: number, at: number, len: number, word: number, generation: number) => {
        try {
          const unit = new WebAssembly.Instance(this.moduleAt(at, len, word >>> 0, generation), this.unitImports);
          this.ensure(index);
          this.table.set(index, unit.exports.f);
          return 1;
        } catch (error) {
          this.log(`a translated module was rejected: ${String(error)}`);
          return 0;
        }
      },
      // one module of several units: its functions f<k> go into the table indices of the pairs
      host_install_fns: (pairs: number, count: number, at: number, len: number, word: number, generation: number) => {
        try {
          const unit = new WebAssembly.Instance(this.moduleAt(at, len, word >>> 0, generation), this.unitImports);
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
      host_precompile: (
        at: number,
        len: number,
        word: number,
        generation: number,
        fns: number,
        flag: number,
        ctx: number,
      ) => {
        const r = ring();
        if (Atomics.load(r, COMPILE.WRITTEN) - Atomics.load(r, COMPILE.TAKEN) >= COMPILE.ENTRIES - 8) return 0;
        const seq = Atomics.add(r, COMPILE.WRITTEN, 1);
        const e = COMPILE.FIRST + (seq % COMPILE.ENTRIES) * COMPILE.ENTRY;
        r[e + 1] = Math.floor(at / STORE_PIECE);
        r[e + 2] = at % STORE_PIECE;
        r[e + 3] = len;
        r[e + 4] = fns;
        r[e + 5] = flag;
        r[e + 6] = ctx;
        r[e + 7] = word;
        r[e + 8] = generation;
        Atomics.store(r, e, seq + 1);
        Atomics.add(r, COMPILE.WAKE, 1);
        Atomics.notify(r, COMPILE.WAKE, 1);
        return 1;
      },
      // modules were sent to this thread since it last went back to its event loop (at most every 0.2 ms): the
      // processor's run returns, the messages are taken (`takeSent`), and it is called again
      // (and modules gone meanwhile are let go here: a turn may not come for a long while)
      host_inbox: () => {
        this.dropGone();
        this.collector.say(this.given.size);
        return this.mods.length !== 0 &&
          Atomics.load(this.words, WORDS.MODS) !== this.modsSeen &&
          performance.now() - this.lastTurn >= 0.2
          ? 1
          : 0;
      },
      host_now_ns: () => (performance.timeOrigin + performance.now()) * 1e6,
      host_log: (ptr: number, len: number) =>
        this.log(`${new Date().toISOString().slice(11, 19)} ${new TextDecoder().decode(this.bytes(ptr, len).slice())}`),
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
export async function compileAhead(start: CompilerStart, log: (text: string) => void): Promise<never> {
  const ring = new Int32Array(start.shared.compile);
  // (the finalizers that count the modules collected run between tasks: the thread waits on its event loop, and
  // gives it a turn every 64 modules)
  const collector = new Collector(`compiling thread ${start.n}`, log);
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
  let made = 0;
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
    const woken = Atomics.load(ring, COMPILE.WAKE);
    const seq = Atomics.load(ring, COMPILE.TAKEN);
    if (seq === Atomics.load(ring, COMPILE.WRITTEN)) {
      // (Atomics.waitAsync is in the browsers the product needs; the types here are ES2023's)
      const waited = (
        Atomics as unknown as {
          waitAsync(a: Int32Array, i: number, v: number): { async: boolean; value: Promise<string> | string };
        }
      ).waitAsync(ring, COMPILE.WAKE, woken);
      if (waited.async) await waited.value;
      continue;
    }
    if (Atomics.compareExchange(ring, COMPILE.TAKEN, seq, seq + 1) !== seq) continue;
    const e = COMPILE.FIRST + (seq % COMPILE.ENTRIES) * COMPILE.ENTRY;
    while (Atomics.load(ring, e) !== seq + 1) {
      // (the writer is between taking the number and writing the entry)
    }
    const [piece, off, len, fns, flag, ctx, word, generation] = [
      ring[e + 1],
      ring[e + 2],
      ring[e + 3],
      ring[e + 4],
      ring[e + 5] >>> 0,
      ring[e + 6],
      ring[e + 7] >>> 0,
      ring[e + 8],
    ];
    // (a module gone already is not made, nor one every processor's thread holds compiled: the room of its bytes is
    // free then, and may hold another's)
    if (word !== 0 && !needed(start.memory, word, generation, start.mods.length)) {
      Atomics.store(new Int32Array(start.memory.buffer), flag >>> 2, 1);
      continue;
    }
    try {
      const code = new Uint8Array(start.shared.store[piece], off, len).slice();
      // (and the bytes were read before their room could be freed)
      if (word !== 0 && !needed(start.memory, word, generation, start.mods.length)) {
        Atomics.store(new Int32Array(start.memory.buffer), flag >>> 2, 1);
        continue;
      }
      const mod = new WebAssembly.Module(code);
      collector.hold(mod);
      // The module goes to every processor's thread before its code is made, and this thread waits (3 ms at most)
      // until they have taken it. The browser counts against a thread, as memory held outside its heap, the size of
      // the code a module has when the thread gets the module: made on each thread, or sent once compiled, that count
      // grows by the code of every module, and past about 8 GB in a thread its collector runs every few megabytes.
      if (start.mods.length !== 0 && word !== 0) {
        const message: ModMessage = { from: start.n, word, generation, mod };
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
      if (kept.length > (start.mods.length !== 0 ? 64 : 2048)) collector.letGo(kept.splice(0, kept.length >> 1).length);
      collector.prompt();
      if (++made % 64 === 0) {
        await turn();
        collector.say();
      }
    } catch (error) {
      log(`compiling ahead failed: ${String(error)}`);
    }
    Atomics.store(new Int32Array(start.memory.buffer), flag >>> 2, 1);
  }
}
