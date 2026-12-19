// One CPU of the kernel for wasm (third_party/linux): this thread's instance of the kernel on the guest's memory, the
// engine's module beside it, which runs the user programs (the kernel imports it as "engine", and answers its
// questions to the machine), and the devices' module (imported as "devices": their registers). The first CPU's makes
// the engine and the devices, and the device tree the kernel starts from; another CPU's thread enters the kernel on
// the CPU's idle task when the kernel starts it (arch/wasm/kernel/smp.c). The kernel's tasks switch within the
// thread: each task's kernel side is a wasm stack of its own, which the switch suspends and another switch resumes
// (JavaScript Promise Integration: arch/wasm/kernel/process.c); a task stays on the CPU whose thread holds its stack.
import { EngineThread, engineMemory, rooms } from "@tidemarksh/engine";
import { type Devices, devicesInstance } from "./devices.ts";
import { PIECE, openFile, packState, unpackState } from "./files.ts";
import {
  type CpuMessage,
  type CpuSecondary,
  type CpuStart,
  INPUT_AT,
  INPUT_BYTES,
  INPUT_HEAD,
  INPUT_TAIL,
  clock,
} from "./shared.ts";
import { parentPort } from "./port.ts";

// JavaScript Promise Integration, as far as this needs it (not yet in TypeScript's library)
interface Jspi {
  // (an import of the instance: neither a function nor another kind TypeScript knows)
  Suspending: new (f: (...args: never[]) => Promise<unknown>) => WebAssembly.ImportValue;
  promising<A extends unknown[]>(f: (...args: A) => unknown): (...args: A) => Promise<unknown>;
}
/** How long a save waits for the devices to be ready to be saved (a disk request, a GPU renderer's contents). */
const SAVE_WAIT_MS = 60_000;
const jspi = WebAssembly as unknown as Jspi;

// (functions of the instance, not methods: they take no `this`)
interface Kernel {
  wasm_boot: (dtb: bigint, sharedAt: bigint) => void;
  wasm_secondary_start: (cpu: number, idle: bigint) => void;
  wasm_resume_start: () => void;
  wasm_secondary_resume: (cpu: number, idle: bigint) => void;
  wasm_task_start: (task: bigint, last: bigint) => void;
  wasm_cpu_areas: () => bigint;
  wasm_timer_changed: () => bigint;
}

// (the engine's exports the page calls to make it: crates/engine/wasm)
interface EngineMake {
  tm_engine_region: (guest: bigint, len: bigint, offset: bigint) => void;
  tm_engine_make: (cpus: number, backing: bigint, userOnly: number) => bigint;
}

/** The machine stops: the kernel asked for it. */
class Stop extends Error {}

const port = await parentPort();
const post = (m: CpuMessage) => port.post(m);
port.listen((m) => {
  const s = m as CpuStart | CpuSecondary;
  if (s.kind === "start")
    start(s).catch((e: unknown) => post({ kind: "stopped", why: String((e as Error)?.stack ?? e) }));
  else if (s.kind === "secondary") secondary(s);
});

const log = (text: string) => post({ kind: "log", text });

/** The first CPU: it makes the engine and the devices and the device tree, and starts the kernel (or a saved machine
 *  goes on). */
async function start(s: CpuStart) {
  // The engine, made for the guest's RAM with the place it shares with the kernel after it: its processors run user
  // mode only, and their system calls and exceptions come back to the kernel.
  const memory = s.memory;
  // a saved machine: its memory first (the kernel's data with it: its instance does not set it up again)
  const saved = s.restore === null ? null : unpackState(s.restore.state);
  if (s.restore !== null && saved !== null) {
    if (saved.header.cpus !== s.cpus || saved.header.bytes !== memory.buffer.byteLength)
      throw new Error(
        `the saved machine had ${saved.header.cpus} CPUs and ${saved.header.bytes} bytes of memory, not ${s.cpus} and ${memory.buffer.byteLength}`,
      );
    // (its pieces that are not zeros, one after another; the memory is zeros elsewhere)
    if (s.restore.memoryBytes !== undefined) {
      const src = s.restore.memoryBytes;
      if (src.byteLength < saved.header.pieces.length * PIECE)
        throw new Error("the saved memory is shorter than it was");
      saved.header.pieces.forEach((piece, k) => {
        new Uint8Array(memory.buffer, piece * PIECE, PIECE).set(src.subarray(k * PIECE, (k + 1) * PIECE));
      });
    } else {
      const f = await openFile(s.restore.memory);
      saved.header.pieces.forEach((piece, k) => {
        if (!f.read(k * PIECE, new Uint8Array(memory.buffer, piece * PIECE, PIECE)))
          throw new Error("the saved memory is shorter than it was");
      });
      f.close();
    }
  }
  const engine = new EngineThread(s.engine.module, engineMemory(), memory, s.engine.shared, null, s.mods, log);
  const make = engine.exports as unknown as EngineMake;
  make.tm_engine_region(0n, BigInt(s.ram), 0n);
  // (the guest's Vulkan's pool is the store's after the RAM: its blobs are placed in the GPU's window as they are mapped)
  const pool = s.screen?.pool ?? 0;
  // (the operating system, the kernel, is outside the processors)
  const sharedAt = make.tm_engine_make(s.cpus, BigInt(s.ram + pool), 1);

  // The devices, and the device tree: below the initramfs (or at the top of the RAM), on pages of its own.
  const devices = devicesInstance(s.devices, memory, engine.exports, null, [], log);
  const dx = devices.exports;
  // (a VirGL GPU's renderer lives in [64 MiB, 256 MiB) of the devices' memory, and the Vulkan renderer in
  // [256 MiB, 512 MiB): their allocator's first chunk must end below them, as for the PC machine's module)
  if (s.screen?.threeD) {
    const heapEnd = ((devices.raw as Record<string, WebAssembly.Global>).__heap_end.value as number) >>> 0;
    if (heapEnd > VIRGL_BASE)
      throw new Stop(`the devices' memory leaves no room for the 3D renderer (their heap ends at ${heapEnd})`);
  }
  const inDevices = (b: Uint8Array) => {
    const at = dx.tm_alloc(Math.max(b.length, 1)) >>> 0;
    new Uint8Array(s.devices.memory.buffer, at, b.length).set(b);
    return at;
  };
  for (const bytes of s.disks) dx.tm_u_disk(BigInt(bytes));
  for (const bytes of s.cds) dx.tm_u_cd(BigInt(bytes));
  s.below.names.forEach((name, k) => {
    const n = new TextEncoder().encode(name);
    dx.tm_u_below(s.below.at + k, inDevices(n), n.length);
  });
  for (const mac of s.nics) dx.tm_u_nic(inDevices(new Uint8Array(mac.split(":").map((b) => parseInt(b, 16)))));
  if (s.seed.length > 0 && dx.tm_u_seed(inDevices(s.seed), s.seed.length) === 0)
    post({ kind: "log", text: "the cloud-init seed's files do not fit a volume" });
  if (s.screen !== null) dx.tm_u_screen(s.screen.threeD ? 1 : 0, BigInt(s.screen.pool));
  dx.tm_u_make(BigInt(s.ram), s.cpus);
  if (saved !== null) {
    if (dx.tm_u_restore(inDevices(saved.devices), saved.devices.length) === 0)
      throw new Error("the saved machine's devices are not these");
    post({ kind: "restored" });
  }
  const DTB_ROOM = 1 << 20;
  const dtbAt = (s.initrdSize > 0 ? s.initrdAt : s.ram) - DTB_ROOM;
  const args = new TextEncoder().encode(s.commandLine);
  const rng = crypto.getRandomValues(new Uint8Array(64));
  const dtbLen =
    saved !== null
      ? 1n
      : dx.tm_u_device_tree(
          BigInt(dtbAt),
          BigInt(DTB_ROOM),
          inDevices(args),
          args.length,
          inDevices(rng),
          rng.length,
          BigInt(s.initrdAt),
          BigInt(s.initrdAt + s.initrdSize),
        );
  if (dtbLen === 0n) throw new Error("the device tree does not fit its room");
  // (rooms in the engine's memory for the thread that translates, the watcher, the disks' thread, the other CPUs'
  // and the network's; in the devices', for the disks' thread, the other CPUs' and the network's)
  post({
    kind: "engine",
    engineMemory: engine.memory,
    // (the translator, the watcher, the disks, the other CPUs, the network, the screen)
    engineRooms: engine.rooms(4 + s.cpus),
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    // (the disks, the other CPUs, the network, the screen)
    devicesRooms: rooms(devices.raw as Record<string, any>, 2 + s.cpus),
  });

  // Saving the machine (every task parked, the other CPUs held: arch/wasm/kernel/park.c): its memory (the pieces
  // that are not zeros), its devices' state, its clock; then the page stops it.
  const snapshot = async (): Promise<number> => {
    refused = "";
    if (s.save === null) return -95;
    // (not yet: a disk request is in flight, or a VirGL GPU's renderer is writing its contents to the save's file;
    // asked again for a while, each asking moving the GPU's save on)
    let len = dx.tm_u_save() >>> 0;
    for (const until = performance.now() + SAVE_WAIT_MS; len === 0 && performance.now() < until;) {
      await new Promise((resolve) => setTimeout(resolve, 5));
      len = dx.tm_u_save() >>> 0;
    }
    if (len === 0) return -16;
    if (len === 0xffffffff) {
      refused = "the GPU's renderer cannot be saved (the machine's log says why)";
      return -95;
    }
    const devicesState = new Uint8Array(s.devices.memory.buffer, dx.tm_u_saved() >>> 0, len).slice();
    const clockNs = clock(s.origin, s.stood)();
    const bytes = memory.buffer.byteLength;
    const f = await openFile(s.save.memory, true);
    f.truncate(0);
    const pieces: number[] = [];
    for (let piece = 0; piece < bytes / PIECE; piece++) {
      if (new BigUint64Array(memory.buffer, piece * PIECE, PIECE / 8).some((w) => w !== 0n)) {
        f.write(pieces.length * PIECE, new Uint8Array(memory.buffer, piece * PIECE, PIECE));
        pieces.push(piece);
      }
    }
    f.close();
    const st = await openFile(s.save.state, true);
    const packed = packState({ version: 2, clock: clockNs.toString(), cpus: s.cpus, bytes, pieces }, devicesState);
    st.truncate(0);
    st.write(0, packed);
    st.close();
    post({ kind: "saved", ok: true, why: "" });
    // (the page stops the machine)
    return new Promise<number>(() => {});
  };
  // A VirGL GPU's renderers: the page starts them, and the kernel starts once they say they run (or cannot). The kernel
  // asks the GPU for its capability sets as it boots (at a fifth of a second) and gives up after 5 seconds, which the
  // renderers' start in the GPU worker may take: the PC machines boot their firmware first.
  if (s.screen?.threeD && s.screen.renderers) {
    const links = [dx.tm_u_gpu_link() >>> 0, dx.tm_u_gpu_vulkan_link() >>> 0];
    post({ kind: "gpu", link: links[0], vulkan: links[1] });
    await renderersStarted(
      s.devices.memory,
      links.filter((l) => l !== 0),
    );
  }
  const k = kernelOn(s, engine, devices.exports, snapshot);
  dx.tm_u_areas(k.wasm_cpu_areas());
  post({ kind: "places", areas: Number(k.wasm_cpu_areas()), changed: Number(k.wasm_timer_changed()) });
  if (saved !== null) void run(jspi.promising(k.wasm_resume_start)());
  else void run(jspi.promising(k.wasm_boot)(BigInt(dtbAt), sharedAt));
}

/** Another CPU, which the kernel started: the engine's and the devices' modules on this thread's rooms, the kernel
 *  entered on the CPU's idle task. */
function secondary(s: CpuSecondary) {
  const engine = new EngineThread(
    s.engine.module,
    s.engineMemory,
    s.memory,
    s.engine.shared,
    s.engineRoom,
    s.mods,
    log,
  );
  const devices = devicesInstance(s.devices, s.memory, engine.exports, s.devicesRoom, [], log);
  const k = kernelOn(s, engine, devices.exports, () => Promise.resolve(-95));
  void run(jspi.promising(s.resume ? k.wasm_secondary_resume : k.wasm_secondary_start)(s.cpu, s.idle));
}

/** A task's stack ended: the machine stopped (or failed). */
function run(task: Promise<unknown>) {
  return task.then(
    () => post({ kind: "stopped", why: "a task's stack ended" }),
    (e: unknown) => post({ kind: "stopped", why: e instanceof Stop ? e.message : String((e as Error)?.stack ?? e) }),
  );
}

/** This thread's instance of the kernel, with the page's functions, the engine's and the devices'. */
/** A link's state word (tm_gpu_link::word::STATE) and its values: the renderer starts, runs, or cannot. */
const LINK_STATE = 3;
const LINK_STARTING = 0;
const LINK_FAILED = 2;
/** How long the kernel waits for the renderers' start (ms), before it boots without them. */
const RENDERERS_MOST = 60_000;

/** Until each renderer whose link is at one of `links` (in the devices' memory) runs, or says it cannot. */
async function renderersStarted(memory: WebAssembly.Memory, links: number[]): Promise<void> {
  const t = performance.now();
  for (const link of links) {
    const state = new Int32Array(memory.buffer, link, LINK_STATE + 1);
    while (Atomics.load(state, LINK_STATE) === LINK_STARTING) {
      if (performance.now() - t > RENDERERS_MOST) {
        post({ kind: "log", text: "3D: the renderers did not start: the guest boots without them" });
        return;
      }
      await new Promise((f) => setTimeout(f, 20));
    }
    if (Atomics.load(state, LINK_STATE) === LINK_FAILED) post({ kind: "log", text: "3D: a renderer could not start" });
  }
}

/** The start of a VirGL GPU's renderer's room in the devices' memory. */
const VIRGL_BASE = 64 << 20;

/** Why the last save could not be made (the devices' module said), when the kernel tells the page it could not. */
let refused = "";

function kernelOn(
  s: {
    memory: WebAssembly.Memory;
    kernel: WebAssembly.Module;
    origin: number;
    stood: SharedArrayBuffer;
    input: SharedArrayBuffer;
  },
  engine: EngineThread,
  dx: Devices,
  snapshot: () => Promise<number>,
): Kernel {
  const now = clock(s.origin, s.stood);
  const memory = s.memory;
  // (a copy: TextDecoder does not read shared memory)
  const bytes = (at: bigint, n: bigint) => new Uint8Array(memory.buffer, Number(at), Number(n)).slice();
  const decoder = new TextDecoder();
  // what the console typed: the ring's bytes from its head to its tail
  const ring = new Int32Array(s.input, 0, 2);
  const typed = new Uint8Array(s.input, INPUT_AT, INPUT_BYTES);

  // A task this CPU switched away from: what resumes it, with the task the CPU ran last.
  const waiting = new Map<bigint, (last: bigint) => void>();
  let taskStart: (task: bigint, last: bigint) => Promise<unknown> = () => Promise.resolve();

  const host = {
    console_write: (at: bigint, n: bigint) =>
      post({ kind: "console", text: decoder.decode(bytes(at, n), { stream: true }) }),
    time_ns: () => now(),
    wall_ns: () => BigInt(Date.now()) * 1_000_000n,
    console_read: (at: bigint, n: bigint) => {
      let head = Atomics.load(ring, INPUT_HEAD);
      const tail = Atomics.load(ring, INPUT_TAIL);
      const out = new Uint8Array(memory.buffer, Number(at), Number(n));
      let k = 0;
      while (k < out.length && head !== tail) {
        out[k++] = typed[head];
        head = (head + 1) % INPUT_BYTES;
      }
      Atomics.store(ring, INPUT_HEAD, head);
      return BigInt(k);
    },
    stop: (how: number) => {
      throw new Stop(["the kernel powered off", "the kernel halted", "the kernel restarted"][how] ?? `stop ${how}`);
    },
    stack_trace: () => post({ kind: "console", text: `${new Error("the stack").stack}\n` }),
    // prev's stack waits here until a switch comes back to it (a dead task's, never); next goes on where it waits, or
    // starts
    switch_task: new jspi.Suspending(
      (prev: bigint, next: bigint, dead: number) =>
        new Promise<bigint>((resolve) => {
          if (dead === 0) waiting.set(prev, resolve);
          const resume = waiting.get(next);
          if (resume) {
            waiting.delete(next);
            resume(prev);
          } else {
            // (once prev's stack is suspended)
            queueMicrotask(() => void run(taskStart(next, prev)));
          }
        }),
    ),
    // the engine's modules compiled on other threads, taken between two calls into the modules
    take_sent: new jspi.Suspending(() => engine.takeSent()),
    // another CPU's start: the page gives it a worker of its own (kernel/smp.c)
    start_cpu: (cpu: number, idle: bigint) => post({ kind: "start-cpu", cpu, idle, resume: false }),
    // a restored machine's CPU, on its idle task (arch/wasm/kernel/park.c)
    resume_cpu: (cpu: number, idle: bigint) => post({ kind: "start-cpu", cpu, idle, resume: true }),
    // save the machine (CPU 0's, every task parked), and the end of a request to save that did not
    snapshot: new jspi.Suspending(snapshot),
    saved: (result: number) => {
      if (result === 0) return;
      dx.tm_u_thaw();
      post({
        kind: "saved",
        ok: false,
        why: refused || `the kernel could not stop everything (${result})`,
      });
    },
    // a task that started again on another CPU: its stack here is never resumed
    drop_stack: (task: bigint) => void waiting.delete(task),
  };

  const kernel = new WebAssembly.Instance(s.kernel, {
    env: { memory },
    host,
    engine: engine.exports,
    devices: { mmio_read: dx.tm_u_mmio_read, mmio_write: dx.tm_u_mmio_write },
  });
  const k = kernel.exports as unknown as Kernel;
  // the kernel's answers to the engine's questions
  engine.connect(kernel.exports);
  taskStart = jspi.promising(k.wasm_task_start);
  return k;
}
