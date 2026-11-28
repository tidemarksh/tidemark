// The program product: a Linux kernel for wasm (third_party/linux) on the guest's memory, which runs the user programs
// on the engine (packages/engine and its module); a thread for each CPU, the engine's own threads, and a watcher for
// the CPUs' timers. The page gives the kernels and the engine's modules (each for a 32-bit memory and for a 64-bit
// memory: the guest's memory is a 32-bit memory for a machine of at most 4 GiB, as the system product's), how to start
// a thread, and where the console goes.
import { COMPILERS, engineShared } from "@tidemarksh/engine";
import {
  type CpuMessage,
  type EngineParts,
  type HelperStart,
  MAX_32,
  SHARED_BYTES,
  STORE_PIECES,
  type Spawn,
  type Thread,
  type WatcherStart,
} from "./shared.ts";

export type { Spawn, Thread } from "./shared.ts";

export interface BootOptions {
  /** the kernel for a 32-bit memory (vmlinux.wasm) and for a 64-bit memory (vmlinux-64.wasm) */
  kernel32: WebAssembly.Module;
  kernel64: WebAssembly.Module;
  /** the engine's module for each (engine.wasm, engine-64.wasm) */
  engine32: WebAssembly.Module;
  engine64: WebAssembly.Module;
  /** the size of the guest's memory, in MiB */
  mib: number;
  commandLine?: string;
  /** a cpio archive (newc): the first root file system */
  initramfs?: Uint8Array;
  spawn: Spawn;
  console: (text: string) => void;
  /** the page's own lines (the engine's, a thread's failure) */
  log?: (text: string) => void;
}

export interface Machine {
  /** "32" or "64": the guest's memory's addresses */
  width: 32 | 64;
  /** settles when the machine stops, with why */
  stopped: Promise<string>;
}

export function boot(o: BootOptions): Machine {
  const cpus = 1;
  const bytes = o.mib * 2 ** 20;
  const width = bytes > MAX_32 ? 64 : 32;
  const pages = bytes / 65536;
  const memory =
    width === 64
      ? new WebAssembly.Memory({
          address: "i64",
          initial: BigInt(pages),
          maximum: BigInt(pages),
          shared: true,
        } as never)
      : new WebAssembly.Memory({ initial: pages, maximum: pages, shared: true });
  // the guest's RAM, then the place the kernel and the engine share (counted in the machine's size, as the system
  // product counts it)
  const ram = bytes - cpus * SHARED_BYTES;

  // the initramfs at the top of the RAM, on a page of its own
  let initrdAt = 0;
  const initrdSize = o.initramfs?.length ?? 0;
  if (o.initramfs) {
    initrdAt = Math.floor((ram - initrdSize) / 4096) * 4096;
    new Uint8Array(memory.buffer, initrdAt, initrdSize).set(o.initramfs);
  }

  const engine: EngineParts = { module: width === 64 ? o.engine64 : o.engine32, shared: engineShared(STORE_PIECES) };
  // the threads that compile ahead send each processor's thread the modules they made
  const toCpus: MessagePort[][] = Array.from({ length: COMPILERS }, () => []);
  const fromCompilers: MessagePort[][] = Array.from({ length: cpus }, () => []);
  for (let n = 0; n < COMPILERS; n++) {
    for (let k = 0; k < cpus; k++) {
      const channel = new MessageChannel();
      toCpus[n].push(channel.port1);
      fromCompilers[k].push(channel.port2);
    }
  }

  const log = o.log ?? (() => {});
  const origin = performance.timeOrigin;
  const cpu = o.spawn(new URL("./cpu.ts", import.meta.url));
  const watcher = o.spawn(new URL("./watcher.ts", import.meta.url));
  const threads: Thread[] = [cpu, watcher];
  const helper = (start: HelperStart, transfer: Transferable[] = []) => {
    const t = o.spawn(new URL("./helper.ts", import.meta.url));
    t.onmessage = ({ data }) => log((data as { text: string }).text);
    t.postMessage(start, transfer);
    threads.push(t);
  };
  watcher.onmessage = ({ data }) => log((data as { text: string }).text);
  let engineMemory: WebAssembly.Memory | null = null;
  let watcherRoom: WatcherStart["room"] | null = null;
  const stopped = new Promise<string>((resolve) => {
    cpu.onmessage = ({ data }) => {
      const m = data as CpuMessage;
      if (m.kind === "console") o.console(m.text);
      else if (m.kind === "log") log(m.text);
      else if (m.kind === "engine") {
        // the engine is made: its own threads
        engineMemory = m.engineMemory;
        watcherRoom = m.rooms[1];
        helper({ kind: "translate", engine, engineMemory, guest: memory, room: m.rooms[0] });
        for (let n = 0; n < COMPILERS; n++)
          helper({ kind: "compiler", n, engine, engineMemory, guest: memory, mods: toCpus[n] }, toCpus[n]);
      } else if (m.kind === "places")
        watcher.postMessage({
          kind: "start",
          memory,
          origin,
          areas: m.areas,
          changed: m.changed,
          cpus,
          engine,
          engineMemory: engineMemory!,
          room: watcherRoom!,
        } satisfies WatcherStart);
      else {
        for (const t of threads) t.terminate();
        resolve(m.why);
      }
    };
  });
  cpu.postMessage(
    {
      kind: "start",
      cpu: 0,
      cpus,
      memory,
      kernel: width === 64 ? o.kernel64 : o.kernel32,
      engine,
      mods: fromCompilers[0],
      origin,
      ram,
      initrdAt,
      initrdSize,
      commandLine: o.commandLine ?? "",
    },
    fromCompilers[0],
  );
  return { width, stopped };
}
