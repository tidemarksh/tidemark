// One CPU of the kernel for wasm (third_party/linux): this thread's instance of the kernel on the guest's memory, and
// the engine's module beside it, which runs the user programs (the kernel imports it as "engine", and answers its
// questions to the machine). The kernel's tasks switch within the thread: each task's kernel side is a wasm stack of
// its own, which the switch suspends and another switch resumes (JavaScript Promise Integration:
// arch/wasm/kernel/process.c).
import { EngineThread, engineMemory } from "@tidemarksh/engine";
import { type CpuMessage, type CpuStart, clock } from "./shared.ts";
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
  wasm_boot: (ram: bigint, initrdAt: bigint, initrdSize: bigint, sharedAt: bigint) => void;
  wasm_task_start: (task: bigint, last: bigint) => void;
  wasm_command_line: () => bigint;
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
  if ((m as CpuStart).kind === "start") start(m as CpuStart);
});

function start(s: CpuStart) {
  const now = clock(s.origin);
  const memory = s.memory;
  // (a copy: TextDecoder does not read shared memory)
  const bytes = (at: bigint, n: bigint) => new Uint8Array(memory.buffer, Number(at), Number(n)).slice();
  const decoder = new TextDecoder();

  // The engine, made for the guest's RAM with the place it shares with the kernel after it: its processors run user
  // mode only, and their system calls and exceptions come back to the kernel.
  const engine = new EngineThread(s.engine.module, engineMemory(), memory, s.engine.shared, null, s.mods, (text) =>
    post({ kind: "log", text }),
  );
  const make = engine.exports as unknown as EngineMake;
  make.tm_engine_user_only();
  make.tm_engine_region(0n, BigInt(s.ram), 0n);
  const sharedAt = make.tm_engine_make(s.cpus, BigInt(s.ram));
  // (rooms in the engine's memory for the thread that translates and for the watcher)
  post({ kind: "engine", engineMemory: engine.memory, rooms: engine.rooms(2) });

  // A task this CPU switched away from: what resumes it, with the task the CPU ran last.
  const waiting = new Map<bigint, (last: bigint) => void>();
  let taskStart: (task: bigint, last: bigint) => Promise<unknown> = () => Promise.resolve();
  const run = (task: Promise<unknown>) =>
    task.then(
      () => post({ kind: "stopped", why: "a task's stack ended" }),
      (e: unknown) => post({ kind: "stopped", why: e instanceof Stop ? e.message : String((e as Error)?.stack ?? e) }),
    );

  const host = {
    console_write: (at: bigint, n: bigint) => post({ kind: "console", text: decoder.decode(bytes(at, n)) }),
    time_ns: () => now(),
    stop: (how: number) => {
      throw new Stop(["the kernel powered off", "the kernel halted", "the kernel restarted"][how] ?? `stop ${how}`);
    },
    stack_trace: () => post({ kind: "console", text: `${new Error("the stack").stack}\n` }),
    // prev's stack waits here until a switch comes back to it; next goes on where it waits, or starts
    switch_task: new jspi.Suspending(
      (prev: bigint, next: bigint) =>
        new Promise<bigint>((resolve) => {
          waiting.set(prev, resolve);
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
  };

  // (the devices' module: none yet, so no device answers)
  const devices = { mmio_read: () => -1n, mmio_write: () => {} };
  const kernel = new WebAssembly.Instance(s.kernel, { env: { memory }, host, engine: engine.exports, devices });
  const k = kernel.exports as unknown as Kernel;
  // the kernel's answers to the engine's questions
  engine.connect(kernel.exports);
  taskStart = jspi.promising(k.wasm_task_start);
  post({ kind: "places", areas: Number(k.wasm_cpu_areas()), changed: Number(k.wasm_timer_changed()) });
  const line = new TextEncoder().encode(s.commandLine);
  new Uint8Array(memory.buffer).set([...line, 0], Number(k.wasm_command_line()));
  void run(jspi.promising(k.wasm_boot)(BigInt(s.ram), BigInt(s.initrdAt), BigInt(s.initrdSize), sharedAt));
}
