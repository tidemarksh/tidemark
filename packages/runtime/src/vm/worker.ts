// A thread of a running machine. Every thread instantiates the VM's wasm module on the one shared memory and gives it
// its imports. The first builds the machine and runs processor 0; the others run a processor each, or look at the
// devices every millisecond. Console output, logs and the end are posted to the page.

import {
  CTL,
  type FirstStart,
  INPUT_BYTES,
  STORE_PIECE,
  type ThreadRoom,
  type ThreadStart,
  type VmMessage,
} from "./shared.ts";

// (the worker's global scope, typed as much as is used: the DOM types describe the page, not a worker)
const scope = globalThis as unknown as {
  postMessage(message: unknown): void;
  onmessage: ((event: MessageEvent) => void) | null;
};
const post = (message: VmMessage) => scope.postMessage(message);

/** The stack of each thread other than the first. */
const STACK_BYTES = 8 << 20;
/** Pages the module asks for at the start (`--initial-memory` in `cargo xtask wasm`). */
const INITIAL_PAGES = 1024;

/** Reads of the disk image: synchronous range requests (allowed in workers), made between two guest instructions. */
function readDisk(url: string, offset: number, into: Uint8Array): boolean {
  const request = new XMLHttpRequest();
  request.open("GET", url, false);
  request.responseType = "arraybuffer";
  request.setRequestHeader("Range", `bytes=${offset}-${offset + into.length - 1}`);
  request.send();
  if (request.status !== 206 && request.status !== 200) return false;
  const got = new Uint8Array(request.response as ArrayBuffer);
  if (got.length !== into.length) return false;
  into.set(got);
  return true;
}

scope.onmessage = (event: MessageEvent<FirstStart | ThreadStart>) => {
  const start = event.data;
  const ctl = new Int32Array(start.ctl);
  const input = new Uint8Array(start.input);
  const memory =
    start.role === "first"
      ? new WebAssembly.Memory({ initial: INITIAL_PAGES, maximum: 65536, shared: true })
      : start.memory;
  const module = start.role === "first" ? new WebAssembly.Module(start.wasm as BufferSource) : start.module;
  // The buffer object changes when the memory grows: it is taken at every use. (A wasm i32 arrives signed: addresses
  // above 2 GiB are negative numbers here.)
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
    host_disk_read: (offset: number, ptr: number, len: number) => {
      // (a view of shared memory cannot be read into from a request: through a copy)
      const copy = new Uint8Array(len);
      if (start.disk.bytes === 0 || !readDisk(start.disk.url, offset, copy)) return 0;
      bytes(ptr, len).set(copy);
      return 1;
    },
    host_block_put: (k: number, ptr: number) => {
      const at = (k >>> 0) * 4096;
      if (at + 4096 > start.blocks.length * STORE_PIECE) return 0;
      piece(start.blocks, at, 4096).set(bytes(ptr, 4096));
      return 1;
    },
    host_block_get: (k: number, ptr: number) => {
      bytes(ptr, 4096).set(piece(start.blocks, (k >>> 0) * 4096, 4096));
    },
    host_log: (ptr: number, len: number) => post({ type: "log", text: text(ptr, len) }),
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
        // (a module is compiled from bytes that cannot change under the compiler: a copy)
        const code = piece(start.store, at, len).slice();
        const unit = new WebAssembly.Instance(new WebAssembly.Module(code), unitImports);
        ensure(index);
        table.set(index, unit.exports.f);
        return 1;
      } catch (error) {
        post({ type: "log", text: `a translated module was rejected: ${String(error)}` });
        return 0;
      }
    },
    host_ensure: (index: number) => ensure(index),
    host_clear: (index: number) => {
      ensure(index);
      table.set(index, stub);
    },
  };

  const instance = new WebAssembly.Instance(module, { env: { memory }, host });
  const x = instance.exports as Record<string, any>;
  if (start.role !== "first") {
    // this thread's own stack and thread-local block (the first thread uses the module's)
    x.__stack_pointer.value = start.stackTop & ~15;
    x.__wasm_init_tls(start.tls);
  }
  table = x.__indirect_function_table;
  stub = x.tm_stub;
  tableBase = table.length;
  unitImports = {
    env: { memory, table },
    rt: {
      load: x.rt_load,
      store: x.rt_store,
      load128: x.rt_load128,
      store128: x.rt_store128,
      flags: x.rt_flags,
      div: x.rt_div,
      mulhi: x.rt_mulhi,
      slot: x.rt_slot,
      vop: x.rt_vop,
      fop: x.rt_fop,
      cas: x.rt_cas,
    },
  };

  if (start.role === "devices") {
    // timers and the console, every millisecond; a stop asked for by the page is passed on
    while (x.tm_poll(Atomics.load(ctl, CTL.STOP)) === 0) Atomics.wait(ctl, CTL.TICK, 0, 1);
    return;
  }
  if (start.role === "cpu") {
    x.tm_run_cpu(start.cpu);
    return;
  }
  const first = start as FirstStart;

  const place = (data: Uint8Array) => {
    const ptr = x.tm_alloc(data.length);
    bytes(ptr, data.length).set(data);
    return ptr;
  };
  const cmdline = new TextEncoder().encode(first.cmdline);
  const [k, i, c] = [place(first.kernel), place(first.initrd), place(cmdline)];
  const booted = x.tm_boot(
    first.cpus,
    first.ramMib,
    first.disk.bytes,
    k,
    first.kernel.length,
    i,
    first.initrd.length,
    c,
    cmdline.length,
  );
  if (booted !== 0) {
    post({ type: "ended", code: -1 });
    return;
  }
  // room for the other processors' threads and for the device thread
  const [tlsSize, tlsAlign] = [x.__tls_size.value as number, Math.max(x.__tls_align.value as number, 16)];
  const rooms: ThreadRoom[] = [];
  for (let n = 0; n < first.cpus; n++) {
    const stack = x.tm_alloc(STACK_BYTES) >>> 0;
    const raw = x.tm_alloc(tlsSize + tlsAlign) >>> 0;
    rooms.push({ stackTop: stack + STACK_BYTES, tls: (raw + tlsAlign - 1) & ~(tlsAlign - 1) });
  }
  post({ type: "threads", module, memory, rooms });
  x.tm_run_cpu(0);
  post({ type: "ended", code: x.tm_end() });
};
