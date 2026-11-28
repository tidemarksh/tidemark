// The program product: a Linux kernel for wasm (third_party/linux) on the guest's memory, a thread for each CPU and
// a watcher for their timers. The page gives the kernels (one for a 32-bit memory, one for a 64-bit memory: the
// guest's memory is a 32-bit memory for a machine of at most 4 GiB, as the system product's), how to start a thread,
// and where the console goes.
import { type CpuMessage, MAX_32, type Spawn, type Thread } from "./shared.ts";

export type { Spawn, Thread } from "./shared.ts";

export interface BootOptions {
  /** the kernel for a 32-bit memory (vmlinux.wasm) and for a 64-bit memory (vmlinux-64.wasm) */
  kernel32: WebAssembly.Module;
  kernel64: WebAssembly.Module;
  /** the size of the guest's memory, in MiB */
  mib: number;
  commandLine?: string;
  /** a cpio archive (newc): the first root file system */
  initramfs?: Uint8Array;
  spawn: Spawn;
  console: (text: string) => void;
}

export interface Machine {
  /** "32" or "64": the guest's memory's addresses */
  width: 32 | 64;
  /** settles when the machine stops, with why */
  stopped: Promise<string>;
}

export function boot(o: BootOptions): Machine {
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

  // the initramfs at the top of the guest's memory, on a page of its own
  let initrdAt = 0;
  const initrdSize = o.initramfs?.length ?? 0;
  if (o.initramfs) {
    initrdAt = Math.floor((bytes - initrdSize) / 4096) * 4096;
    new Uint8Array(memory.buffer, initrdAt, initrdSize).set(o.initramfs);
  }

  const origin = performance.timeOrigin;
  const cpu = o.spawn(new URL("./cpu.ts", import.meta.url));
  const watcher = o.spawn(new URL("./watcher.ts", import.meta.url));
  const threads: Thread[] = [cpu, watcher];
  const stopped = new Promise<string>((resolve) => {
    cpu.onmessage = ({ data }) => {
      const m = data as CpuMessage;
      if (m.kind === "console") o.console(m.text);
      else if (m.kind === "places")
        watcher.postMessage({ kind: "start", memory, origin, areas: m.areas, changed: m.changed, cpus: 1 });
      else {
        for (const t of threads) t.terminate();
        resolve(m.why);
      }
    };
  });
  cpu.postMessage({
    kind: "start",
    cpu: 0,
    memory,
    kernel: width === 64 ? o.kernel64 : o.kernel32,
    origin,
    bytes,
    initrdAt,
    initrdSize,
    commandLine: o.commandLine ?? "",
  });
  return { width, stopped };
}
