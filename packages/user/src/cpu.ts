// One CPU of the kernel for wasm (third_party/linux): this thread's instance of the kernel, on the guest's memory.
// The kernel's tasks switch within the thread: each task's kernel side is a wasm stack of its own, which the switch
// suspends and another switch resumes (JavaScript Promise Integration: arch/wasm/kernel/process.c).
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
  wasm_boot: (bytes: bigint, initrdAt: bigint, initrdSize: bigint) => void;
  wasm_task_start: (task: bigint, last: bigint) => void;
  wasm_command_line: () => bigint;
  wasm_cpu_areas: () => bigint;
  wasm_timer_changed: () => bigint;
}

/** The machine stops: the kernel asked for it, or the next step is not here yet. */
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
    // x86-64's struct pt_regs (arch/wasm-abi/x86_64): rip and rsp
    enter_user: (regs: bigint) => {
      const r = new BigUint64Array(memory.buffer, Number(regs), 21);
      throw new Stop(
        `user mode: rip=0x${r[16].toString(16)} rsp=0x${r[19].toString(16)} (the engine runs it: the next step)`,
      );
    },
  };

  const kernel = new WebAssembly.Instance(s.kernel, { env: { memory }, host }).exports as unknown as Kernel;
  taskStart = jspi.promising(kernel.wasm_task_start);
  post({ kind: "places", areas: Number(kernel.wasm_cpu_areas()), changed: Number(kernel.wasm_timer_changed()) });
  const line = new TextEncoder().encode(s.commandLine);
  new Uint8Array(memory.buffer).set([...line, 0], Number(kernel.wasm_command_line()));
  void run(jspi.promising(kernel.wasm_boot)(BigInt(s.bytes), BigInt(s.initrdAt), BigInt(s.initrdSize)));
}
