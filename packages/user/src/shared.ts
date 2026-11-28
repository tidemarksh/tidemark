// What the page's threads share about the kernel for wasm (third_party/linux): the messages between them, the clock,
// and the places in the guest's memory the kernel shows them (arch/wasm/include/asm/irq.h).

/** A thread of the page: a Web Worker, or Node.js's worker_threads made to look like one (tests/user/boot.mjs). */
export interface Thread {
  postMessage(message: unknown): void;
  onmessage: ((event: MessageEvent) => void) | null;
  terminate(): void;
}

/** Starts a thread running the module at `url` (cpu.ts, watcher.ts). */
export type Spawn = (url: URL) => Thread;

/** The guest's memory: a 32-bit memory for a machine of at most 4 GiB, a 64-bit one beyond. */
export const MAX_32 = 2 ** 32;

/**
 * The clock every thread reads: nanoseconds since `origin` (the first thread's performance.timeOrigin). A thread's own
 * performance.now() starts at its own origin; the difference keeps the numbers small, and so precise.
 */
export function clock(origin: number): () => bigint {
  const offset = performance.timeOrigin - origin;
  return () => BigInt(Math.round((offset + performance.now()) * 1e6));
}

/** A CPU's area (struct wasm_cpu_area): its pending interrupts (a bit each), then its timer's deadline. */
export const AREA_BYTES = 64;
export const AREA_PENDING = 0;
export const AREA_DEADLINE = 8;
export const IRQ_TIMER = 1;
/** "no deadline" (U64_MAX) */
export const NO_DEADLINE = 2n ** 64n - 1n;

/** The first CPU's thread is told how to start the kernel. */
export interface CpuStart {
  kind: "start";
  cpu: number;
  memory: WebAssembly.Memory;
  kernel: WebAssembly.Module;
  origin: number;
  /** the size of the guest's memory, where the page put the initramfs in it and its size (0: none) */
  bytes: number;
  initrdAt: number;
  initrdSize: number;
  commandLine: string;
}

/** The watcher's thread: where the CPUs' areas are, and the word the kernel changes with a deadline. */
export interface WatcherStart {
  kind: "start";
  memory: WebAssembly.Memory;
  origin: number;
  areas: number;
  changed: number;
  cpus: number;
}

/** What a CPU's thread tells the page. */
export type CpuMessage =
  | { kind: "console"; text: string }
  | { kind: "places"; areas: number; changed: number }
  | { kind: "stopped"; why: string };
