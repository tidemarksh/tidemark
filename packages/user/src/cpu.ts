// One CPU of the kernel for wasm (third_party/linux): this thread's instance of the kernel on the guest's memory, the
// engine's module beside it, which runs the user programs (the kernel imports it as "engine", and answers its
// questions to the machine), and the devices' module (imported as "devices": their registers). The first CPU's makes
// the engine and the devices, and the device tree the kernel starts from; another CPU's thread enters the kernel on
// the CPU's idle task when the kernel starts it (arch/wasm/kernel/smp.c). The kernel's tasks switch within the
// thread: each task's kernel side is a wasm stack of its own, which the switch suspends and another switch resumes
// (JavaScript Promise Integration: arch/wasm/kernel/process.c); a task stays on the CPU whose thread holds its stack.
import { EngineThread, engineMemory, rooms } from "@tidemarksh/engine";
import { type Devices, devicesInstance } from "./devices.ts";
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
const jspi = WebAssembly as unknown as Jspi;

// (functions of the instance, not methods: they take no `this`)
interface Kernel {
  wasm_boot: (dtb: bigint, sharedAt: bigint) => void;
  wasm_secondary_start: (cpu: number, idle: bigint) => void;
  wasm_task_start: (task: bigint, last: bigint) => void;
  wasm_cpu_areas: () => bigint;
  wasm_timer_changed: () => bigint;
}

// (the engine's exports the page calls to make it: crates/engine/wasm)
interface EngineMake {
  tm_engine_user_only: () => void;
  tm_engine_region: (guest: bigint, len: bigint, offset: bigint) => void;
  tm_engine_make: (cpus: number, backing: bigint) => bigint;
}

/** The machine stops: the kernel asked for it. */
class Stop extends Error {}

const port = await parentPort();
const post = (m: CpuMessage) => port.post(m);
port.listen((m) => {
  const s = m as CpuStart | CpuSecondary;
  if (s.kind === "start") start(s);
  else if (s.kind === "secondary") secondary(s);
});

const log = (text: string) => post({ kind: "log", text });

/** The first CPU: it makes the engine and the devices and the device tree, and starts the kernel. */
function start(s: CpuStart) {
  // The engine, made for the guest's RAM with the place it shares with the kernel after it: its processors run user
  // mode only, and their system calls and exceptions come back to the kernel.
  const memory = s.memory;
  const engine = new EngineThread(s.engine.module, engineMemory(), memory, s.engine.shared, null, s.mods, log);
  const make = engine.exports as unknown as EngineMake;
  make.tm_engine_user_only();
  make.tm_engine_region(0n, BigInt(s.ram), 0n);
  const sharedAt = make.tm_engine_make(s.cpus, BigInt(s.ram));

  // The devices, and the device tree: below the initramfs (or at the top of the RAM), on pages of its own.
  const devices = devicesInstance(s.devices, memory, engine.exports, null, [], log);
  const dx = devices.exports;
  const inDevices = (b: Uint8Array) => {
    const at = dx.tm_alloc(Math.max(b.length, 1)) >>> 0;
    new Uint8Array(s.devices.memory.buffer, at, b.length).set(b);
    return at;
  };
  for (const bytes of s.disks) dx.tm_u_disk(BigInt(bytes));
  for (const mac of s.nics) dx.tm_u_nic(inDevices(new Uint8Array(mac.split(":").map((b) => parseInt(b, 16)))));
  if (s.seed.length > 0 && dx.tm_u_seed(inDevices(s.seed), s.seed.length) === 0)
    post({ kind: "log", text: "the cloud-init seed's files do not fit a volume" });
  dx.tm_u_make(BigInt(s.ram), s.cpus);
  const DTB_ROOM = 1 << 20;
  const dtbAt = (s.initrdSize > 0 ? s.initrdAt : s.ram) - DTB_ROOM;
  const args = new TextEncoder().encode(s.commandLine);
  const rng = crypto.getRandomValues(new Uint8Array(64));
  const dtbLen = dx.tm_u_device_tree(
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
    engineRooms: engine.rooms(3 + s.cpus),
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    devicesRooms: rooms(devices.raw as Record<string, any>, 1 + s.cpus),
  });

  const k = kernelOn(s, engine, devices.exports);
  dx.tm_u_areas(k.wasm_cpu_areas());
  post({ kind: "places", areas: Number(k.wasm_cpu_areas()), changed: Number(k.wasm_timer_changed()) });
  void run(jspi.promising(k.wasm_boot)(BigInt(dtbAt), sharedAt));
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
  const k = kernelOn(s, engine, devices.exports);
  void run(jspi.promising(k.wasm_secondary_start)(s.cpu, s.idle));
}

/** A task's stack ended: the machine stopped (or failed). */
function run(task: Promise<unknown>) {
  return task.then(
    () => post({ kind: "stopped", why: "a task's stack ended" }),
    (e: unknown) => post({ kind: "stopped", why: e instanceof Stop ? e.message : String((e as Error)?.stack ?? e) }),
  );
}

/** This thread's instance of the kernel, with the page's functions, the engine's and the devices'. */
function kernelOn(
  s: { memory: WebAssembly.Memory; kernel: WebAssembly.Module; origin: number; input: SharedArrayBuffer },
  engine: EngineThread,
  dx: Devices,
): Kernel {
  const now = clock(s.origin);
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
    start_cpu: (cpu: number, idle: bigint) => post({ kind: "start-cpu", cpu, idle }),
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
