// The light machine: a Linux kernel for wasm (third_party/linux) on the guest's memory, which runs the user programs
// on the engine (packages/engine and its module) and reaches io's devices through the devices' module
// (crates/user/wasm); a thread for each CPU, the engine's own threads, the disks' thread, the network's (as the
// PC machine's), and a watcher for the CPUs' timers. The page gives the kernels and the modules (each for a 32-bit memory and for a 64-bit memory: the guest's
// memory is a 32-bit memory for a machine of at most 4 GiB, as the PC machine's), the disks, how to start a
// thread, and where the console goes.
import { COMPILERS, SHARED_BYTES, type ThreadRoom, engineShared } from "@tidemarksh/engine";
import type { NetworkStart, NicStart, RelayLink } from "@tidemarksh/net";
import {
  AGENT_RING_BYTES,
  AgentQueue,
  type FileAt,
  type GuestConnection,
  type GuestDatagrams,
  Portal,
  releaseLocks,
} from "@tidemarksh/machine";
import { unpackState } from "./files.ts";
import {
  type CpuMessage,
  type CpuSecondary,
  type DiskImage,
  type DiskStart,
  type EngineParts,
  type HelperStart,
  type NetMessage,
  type NetStart,
  AREA_PENDING,
  INPUT_AT,
  INPUT_BYTES,
  IRQ_CTRL_ALT_DEL,
  IRQ_POWER,
  IRQ_SUSPEND,
  INPUT_HEAD,
  INPUT_TAIL,
  EVENT_KEY,
  EVENT_POINTER,
  EVENT_WHEEL,
  INPUT_EVENTS,
  INPUT_EVENTS_BYTES,
  type ScreenMessage,
  type ScreenStart,
  IRQ_PAUSE,
  PAUSE_BYTES,
  PAUSE_SINCE,
  PAUSE_TOTAL,
  AREA_PAUSED,
  AREA_BYTES,
  MAX_32,
  VULKAN_POOL,
  STORE_PIECES,
  type Script,
  type Spawn,
  type Thread,
  type WatcherStart,
} from "./shared.ts";

export type { DiskImage, Spawn, Thread } from "./shared.ts";
export type { NetworkStart, NicStart, RelayLink } from "@tidemarksh/net";

export interface BootOptions {
  /** the kernel, the engine's module and the devices' of the machine's memory's width (`memoryWidth`): vmlinux.wasm,
   *  engine.wasm and devices.wasm for a 32-bit memory, the `-64` ones for a 64-bit memory */
  kernel: WebAssembly.Module;
  engine: WebAssembly.Module;
  devices: WebAssembly.Module;
  /** the disks, in order (the first is /dev/vda) */
  disks?: DiskImage[];
  /** the images the disks are over (their qcow2 backing files), by the names the disks give them */
  below?: (DiskImage & { name: string })[];
  /** the CD/DVD drives (virtio SCSI), in order (the first is /dev/sr0), each with the image it holds, or empty */
  cds?: (DiskImage | null)[];
  /** the cloud-init seed's files (NoCloud: meta-data, user-data, ...), a read-only disk after the others */
  seed?: { name: string; data: Uint8Array }[];
  /** the network cards (their MAC addresses and networks), the networks they are on, and the relay to the internet,
   *  as the PC machine takes them; the leases of a network this tab served (to keep), and the relay's
   *  state */
  nics?: NicStart[];
  networks?: NetworkStart[];
  relay?: { url: string; user: string; password: string } | null;
  keep?: (network: string, leases: Uint8Array) => void;
  linked?: (link: RelayLink) => void;
  /** where the machine's state goes when it is saved (Suspend: two files, its memory and the rest), and a saved
   *  state to go on from instead of booting (its memory's file and the other file's bytes; the same disks, cards,
   *  CPUs and memory) */
  saveTo?: { memory: FileAt; state: FileAt };
  restore?: { memory: FileAt; memoryBytes?: Uint8Array; state: Uint8Array };
  /** the saved state was taken (its files are not needed any more) */
  restored?: () => void;
  /** the size of the guest's memory, in MiB, and the number of CPUs (default 1) */
  mib: number;
  cpus?: number;
  commandLine?: string;
  /** the screen: a virtio GPU (with 3D, VirGL, if `threeD`: the page's GPU worker renders it; and the guest's Vulkan
   *  if `vulkan`), the tablet and the keyboard; none: the console only */
  screen?: { threeD: boolean; vulkan?: boolean } | null;
  /** where the screen's words are (in `devices`, the devices' module's memory: the 2D screen's pixels are there too;
   *  the 3D's are the GPU worker's) */
  shown?: (screen: { devices: WebAssembly.Memory; guest: WebAssembly.Memory; at: number }) => void;
  /** start a VirGL GPU's renderers (a browser's GPU worker) on the devices' memory, with the device's link and the
   *  Vulkan renderer's (0: not offered); the kernel boots once they run. None: no renderers (the guest's 3D does not
   *  start) */
  renderers?: (gpu: { devices: WebAssembly.Memory; guest: WebAssembly.Memory; link: number; vulkan: number }) => void;
  /** a cpio archive (newc): the first root file system */
  initramfs?: Uint8Array;
  /** where the threads are not a browser's Web Workers (Node.js): how to start one (none: Web Workers) */
  spawn?: Spawn;
  console: (text: string) => void;
  /** the page's own lines (the engine's, a thread's failure) */
  log?: (text: string) => void;
}

export interface Machine {
  /** "32" or "64": the guest's memory's addresses */
  width: 32 | 64;
  /** settles when the machine stops, with why */
  stopped: Promise<string>;
  /** connect to the guest's TCP `port` (the portal's way to the guest's servers) */
  connect: (port: number) => Promise<GuestConnection>;
  /** exchange datagrams with the guest's UDP `port` */
  connectUdp: (port: number) => Promise<GuestDatagrams>;
  /** bytes for the guest agent (qemu-ga, on the port `org.qemu.guest_agent.0`); what it writes */
  agentSend: (bytes: Uint8Array) => void;
  onAgent: (listener: (bytes: Uint8Array) => void) => () => void;
  /** type on the console (text, or bytes as a terminal sends them) */
  type: (text: string) => void;
  write: (bytes: Uint8Array) => void;
  /** the power button (the guest powers off in order), Ctrl+Alt+Del (init's: systemd reboots) */
  powerButton: () => void;
  ctrlAltDel: () => void;
  /** stop at once, as a pulled power cord (`stopped` settles with "stopped") */
  stop: () => void;
  /** a key (its scan code set 1 bytes, up to 4, the first in the lowest byte; their number), the pointer at (x, y) in
   *  the screen's pixels with these buttons, the wheel; and the screen size the page would like */
  key: (bytes: number, len: number) => void;
  pointer: (x: number, y: number, buttons: number) => void;
  wheel: (steps: number) => void;
  preferSize: (width: number, height: number) => void;
  /** Pause: every CPU holds where it is and the guest's clock stands still; and on again */
  pause: () => void;
  resume: () => void;
  /** save the machine's state and stop (`stopped` settles with "saved"); false: it could not, and goes on */
  suspend: () => Promise<{ ok: boolean; why: string }>;
}

/** The width of the memory of a machine of `mib` MiB with this screen (so of the modules it runs: `BootOptions`): 64
 *  past 4 GiB, the guest's Vulkan's pool counted. */
export function memoryWidth(mib: number, screen: BootOptions["screen"]): 32 | 64 {
  const pool = screen?.threeD && screen.vulkan ? VULKAN_POOL : 0;
  return mib * 2 ** 20 + pool > MAX_32 ? 64 : 32;
}

export function boot(o: BootOptions): Machine {
  const cpus = o.cpus ?? 1;
  // (the guest's Vulkan's pool after the RAM: the memory holds both)
  const pool = o.screen?.threeD && o.screen.vulkan ? VULKAN_POOL : 0;
  const bytes = o.mib * 2 ** 20 + pool;
  const width = memoryWidth(o.mib, o.screen);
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
  const ram = o.mib * 2 ** 20 - cpus * SHARED_BYTES;

  // the initramfs at the top of the RAM, on a page of its own
  let initrdAt = 0;
  const initrdSize = o.initramfs?.length ?? 0;
  if (o.initramfs) {
    initrdAt = Math.floor((ram - initrdSize) / 4096) * 4096;
    new Uint8Array(memory.buffer, initrdAt, initrdSize).set(o.initramfs);
  }

  const engine: EngineParts = { module: o.engine, shared: engineShared(STORE_PIECES) };
  const devices = {
    module: o.devices,
    // (as large as the module was linked to start with: 64 MiB; with a VirGL GPU, up to the end of its renderer's room
    // [64 MiB, 256 MiB), and with the guest's Vulkan up to the end of the Vulkan renderer's [256 MiB, 512 MiB), which
    // the module's allocator then never uses, as the PC machine's)
    memory: new WebAssembly.Memory({
      initial: pool > 0 ? 8192 : o.screen?.threeD ? 4096 : 1024,
      maximum: 65536,
      shared: true,
    }),
  };
  const disks = o.disks ?? [];
  const cds = o.cds ?? [];
  const below = o.below ?? [];
  const nics = o.nics ?? [];
  const screen = o.screen ?? null;
  // the page's connections to the guest's ports, through the network's thread
  const portalChannel = new MessageChannel();
  const portal = new Portal(portalChannel.port1);
  // the guest agent's bytes: to the screen's thread through a ring (what does not fit waits), from it in messages
  const agent = new SharedArrayBuffer(AGENT_RING_BYTES);
  const agentPending = new AgentQueue();
  const agentListeners = new Set<(bytes: Uint8Array) => void>();
  // the user's keys and pointer for the screen's thread
  const events = new SharedArrayBuffer(INPUT_EVENTS_BYTES);
  const eventRing = new Int32Array(events);
  const event = (kind: number, a: number, b: number, c: number) => {
    const w = Atomics.load(eventRing, INPUT_EVENTS.WRITE);
    // (a full ring drops the event)
    if (((w - Atomics.load(eventRing, INPUT_EVENTS.READ)) | 0) >= INPUT_EVENTS.COUNT) return;
    const at = INPUT_EVENTS.FIRST + (w & (INPUT_EVENTS.COUNT - 1)) * INPUT_EVENTS.SIZE;
    eventRing.set([kind, a, b, c], at);
    Atomics.store(eventRing, INPUT_EVENTS.WRITE, (w + 1) | 0);
    Atomics.notify(eventRing, INPUT_EVENTS.WRITE);
  };
  // the seed's files packed: for each, its name's length and name, its length and bytes (32-bit little-endian)
  const seed = pack((o.seed ?? []).flatMap((f) => [new TextEncoder().encode(f.name), f.data]));
  const input = new SharedArrayBuffer(INPUT_AT + INPUT_BYTES);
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
  // (a saved machine's clock goes on from where it was saved)
  const origin =
    o.restore === undefined
      ? performance.timeOrigin
      : performance.timeOrigin + performance.now() - Number(BigInt(unpackState(o.restore.state).header.clock)) / 1e6;
  // (the clock's pauses: every thread's clock stands still while the machine is paused)
  const stood = new SharedArrayBuffer(PAUSE_BYTES);
  const cpu = thread(o, "cpu");
  const watcher = thread(o, "watcher");
  // (the other CPUs' threads, started now: they load while the first boots)
  const others = Array.from({ length: cpus - 1 }, () => thread(o, "cpu"));
  const threads: Thread[] = [cpu, watcher, ...others];
  const helper = (start: HelperStart, transfer: Transferable[] = []) => {
    const t = thread(o, "helper");
    t.onmessage = ({ data }) => log((data as { text: string }).text);
    t.postMessage(start, transfer);
    threads.push(t);
  };
  watcher.onmessage = ({ data }) => log((data as { text: string }).text);
  let engineMemory: WebAssembly.Memory | null = null;
  let watcherRoom: WatcherStart["room"] | null = null;
  // (the other CPUs' rooms in the engine's memory and the devices')
  let cpuRooms: { engine: ThreadRoom; devices: ThreadRoom }[] = [];
  const disk = thread(o, "disk");
  disk.onmessage = ({ data }) => log((data as { text: string }).text);
  threads.push(disk);
  let areas = 0;
  /** the word the watcher sleeps on (the kernel's: it notifies it when it changes a deadline) */
  let changed = 0;
  let saving: ((r: { ok: boolean; why: string }) => void) | undefined;
  /** What was typed and the console's ring has no room for yet, in order (`typedAt`: how much of the first went in). */
  const typedPending: Uint8Array[] = [];
  let typedAt = 0;
  let end: (why: string) => void = () => {};
  const stopped = new Promise<string>((resolve) => {
    end = (why) => {
      for (const t of threads) t.terminate();
      end = () => {};
      typedPending.length = 0;
      // (a terminated thread closes none of its files: in Node.js, their locks are let go here)
      const files = [...(o.disks ?? []), ...(o.below ?? [])].flatMap((d) => [
        d.file,
        ...(d.remote ? [d.remote.fetched] : []),
      ]);
      if (o.saveTo !== undefined) files.push(o.saveTo.memory, o.saveTo.state);
      if (o.restore !== undefined && o.restore.memoryBytes === undefined) files.push(o.restore.memory);
      void releaseLocks(files).finally(() => resolve(why));
    };
    cpu.onmessage = ({ data }) => {
      const m = data as CpuMessage;
      if (m.kind === "console") o.console(m.text);
      else if (m.kind === "log") log(m.text);
      else if (m.kind === "engine") {
        // the engine is made: its own threads
        engineMemory = m.engineMemory;
        watcherRoom = m.engineRooms[1];
        cpuRooms = m.engineRooms
          .slice(3, 3 + cpus - 1)
          .map((engine, k) => ({ engine, devices: m.devicesRooms[1 + k] }));
        if (nics.length > 0) {
          const net = thread(o, "net");
          threads.push(net);
          net.onmessage = ({ data }) => {
            const n = data as NetMessage;
            if (n.kind === "log") log(n.text);
            else if (n.kind === "leases") o.keep?.(n.network, n.leases);
            else o.linked?.(n.link);
          };
          net.postMessage(
            {
              kind: "start",
              guest: memory,
              engine,
              engineMemory,
              engineRoom: m.engineRooms[3 + cpus - 1],
              devices,
              devicesRoom: m.devicesRooms[cpus],
              nics,
              networks: o.networks ?? [],
              relay: o.relay ?? null,
              portal: portalChannel.port2,
            } satisfies NetStart,
            [portalChannel.port2],
          );
        }
        {
          const t = thread(o, "screen");
          threads.push(t);
          t.onmessage = ({ data }) => {
            const n = data as ScreenMessage | { kind: "log"; text: string };
            if (n.kind === "log") log(n.text);
            else if (n.kind === "agent") for (const l of agentListeners) l(n.bytes);
            else o.shown?.({ devices: devices.memory, guest: memory, at: n.at });
          };
          t.postMessage({
            kind: "start",
            guest: memory,
            engine,
            engineMemory,
            engineRoom: m.engineRooms[3 + cpus],
            devices,
            devicesRoom: m.devicesRooms[cpus + 1],
            events,
            screen: screen !== null,
            agent,
          } satisfies ScreenStart);
        }
        helper({ kind: "translate", engine, engineMemory, guest: memory, room: m.engineRooms[0] });
        disk.postMessage({
          kind: "start",
          guest: memory,
          engine,
          engineMemory,
          engineRoom: m.engineRooms[2],
          devices,
          devicesRoom: m.devicesRooms[0],
          disks,
          cds: cds.filter((c) => c !== null),
          below,
        } satisfies DiskStart);
        for (let n = 0; n < COMPILERS; n++)
          helper({ kind: "compiler", n, engine, engineMemory, guest: memory, mods: toCpus[n] }, toCpus[n]);
      } else if (m.kind === "start-cpu") startCpu(m.cpu, m.idle, m.resume);
      else if (m.kind === "restored") o.restored?.();
      else if (m.kind === "saved") {
        const done = saving;
        saving = undefined;
        if (m.ok) end("saved");
        done?.({ ok: m.ok, why: m.why });
      } else if (m.kind === "gpu") {
        o.renderers?.({ devices: devices.memory, guest: memory, link: m.link, vulkan: m.vulkan });
      } else if (m.kind === "places") {
        areas = m.areas;
        changed = m.changed;
        watcher.postMessage({
          kind: "start",
          memory,
          origin,
          stood,
          areas: m.areas,
          changed: m.changed,
          cpus,
          engine,
          engineMemory: engineMemory!,
          room: watcherRoom!,
        } satisfies WatcherStart);
      } else end(m.why);
    };
  });
  cpu.postMessage(
    {
      kind: "start",
      cpu: 0,
      cpus,
      memory,
      kernel: o.kernel,
      engine,
      devices,
      mods: fromCompilers[0],
      origin,
      stood,
      ram,
      initrdAt,
      initrdSize,
      commandLine: o.commandLine ?? "",
      disks: disks.map((d) => d.bytes),
      cds: cds.map((c) => c?.bytes ?? 0),
      below: { at: disks.length + cds.filter((c) => c !== null).length, names: below.map((b) => b.name) },
      seed,
      nics: nics.map((n) => n.mac),
      screen: screen === null ? null : { threeD: screen.threeD, pool, renderers: o.renderers !== undefined },
      input,
      save: o.saveTo ?? null,
      restore: o.restore ?? null,
    },
    fromCompilers[0],
  );
  /** Another CPU, which the kernel starts: a thread of its own (started with the machine: a worker takes about
   *  0.14 s to load its script, which the kernel would wait for), on its rooms and its ports from the compilers. */
  function startCpu(k: number, idle: bigint, resume: boolean) {
    const t = others[k - 1];
    t.onmessage = cpu.onmessage;
    t.postMessage(
      {
        kind: "secondary",
        cpu: k,
        idle,
        resume,
        memory,
        kernel: o.kernel,
        engine,
        engineMemory: engineMemory!,
        engineRoom: cpuRooms[k - 1].engine,
        devices,
        devicesRoom: cpuRooms[k - 1].devices,
        mods: fromCompilers[k],
        origin,
        stood,
        input,
      } satisfies CpuSecondary,
      fromCompilers[k],
    );
  }

  const ring = new Int32Array(input, 0, 2);
  const typed = new Uint8Array(input, INPUT_AT, INPUT_BYTES);
  // What is typed goes into the console's ring, which the guest empties as it reads (its console polls it); what does
  // not fit waits, and goes in as room is made.
  const feedTyped = () => {
    const head = Atomics.load(ring, INPUT_HEAD);
    let tail = Atomics.load(ring, INPUT_TAIL);
    while (typedPending.length > 0) {
      const first = typedPending[0];
      while (typedAt < first.length && (tail + 1) % INPUT_BYTES !== head) {
        typed[tail] = first[typedAt++];
        tail = (tail + 1) % INPUT_BYTES;
      }
      if (typedAt < first.length) break;
      typedPending.shift();
      typedAt = 0;
    }
    Atomics.store(ring, INPUT_TAIL, tail);
    if (typedPending.length > 0) setTimeout(feedTyped, 5);
  };
  const write = (bytes: Uint8Array) => {
    const idle = typedPending.length === 0;
    // (a copy: the caller may use its bytes again)
    if (bytes.length > 0) typedPending.push(bytes.slice());
    if (idle) feedTyped();
  };
  const type = (text: string) => write(new TextEncoder().encode(text));
  // (an interrupt of CPU 0's: it takes it at its next one, its timer's at the latest, or when it wakes)
  const raise = (bit: number) => {
    if (areas === 0) return;
    const pending = new Int32Array(memory.buffer, areas + AREA_PENDING, 1);
    Atomics.or(pending, 0, bit);
    Atomics.notify(pending, 0);
  };
  return {
    width,
    stopped,
    type,
    write,
    pause: () => {
      if (areas === 0 || changed === 0) return;
      const all = Array.from({ length: cpus }, (_, k) => k);
      for (const k of all) {
        Atomics.store(new Int32Array(memory.buffer, areas + k * AREA_BYTES + AREA_PAUSED, 1), 0, 1);
        const pending = new Int32Array(memory.buffer, areas + k * AREA_BYTES + AREA_PENDING, 1);
        Atomics.or(pending, 0, IRQ_PAUSE);
        Atomics.notify(pending, 0);
      }
      // (the watcher stops the CPUs' programs)
      Atomics.notify(new Int32Array(memory.buffer, changed, 1), 0);
      // the clock stops once every CPU holds
      void (async () => {
        for (const k of all) {
          const paused = new Int32Array(memory.buffer, areas + k * AREA_BYTES + AREA_PAUSED, 1);
          for (;;) {
            const v = Atomics.load(paused, 0);
            if (v !== 1) break;
            const w = (Atomics as unknown as { waitAsync: WaitAsync }).waitAsync(paused, 0, 1, Infinity);
            if (w.async) await w.value;
          }
        }
        if (Atomics.load(new Int32Array(memory.buffer, areas + AREA_PAUSED, 1), 0) !== 2) return;
        const words = new BigInt64Array(stood);
        Atomics.compareExchange(
          words,
          PAUSE_SINCE,
          0n,
          BigInt(Math.round((performance.timeOrigin - origin + performance.now()) * 1e6)),
        );
      })();
    },
    resume: () => {
      if (areas === 0) return;
      // the clock goes on, then the CPUs
      const words = new BigInt64Array(stood);
      const since = Atomics.exchange(words, PAUSE_SINCE, 0n);
      if (since !== 0n) {
        const real = BigInt(Math.round((performance.timeOrigin - origin + performance.now()) * 1e6));
        Atomics.add(words, PAUSE_TOTAL, real - since);
      }
      for (let k = 0; k < cpus; k++) {
        const paused = new Int32Array(memory.buffer, areas + k * AREA_BYTES + AREA_PAUSED, 1);
        Atomics.store(paused, 0, 0);
        Atomics.notify(paused, 0);
      }
    },
    connect: (port) =>
      nics.length > 0 ? portal.connect(port) : Promise.reject(new Error("the machine has no network card")),
    connectUdp: (port) =>
      nics.length > 0 ? portal.connectUdp(port) : Promise.reject(new Error("the machine has no network card")),
    agentSend: (bytes) => {
      const idle = agentPending.empty;
      agentPending.push(bytes);
      if (!idle) return;
      const feed = () => {
        // (the thread looks at the ring when woken, or within a frame)
        if (agentPending.feed(agent)) Atomics.notify(eventRing, INPUT_EVENTS.WRITE);
        if (!agentPending.empty) setTimeout(feed, 2);
      };
      feed();
    },
    onAgent: (listener) => {
      agentListeners.add(listener);
      return () => agentListeners.delete(listener);
    },
    key: (bytes, len) => event(EVENT_KEY, bytes, len, 0),
    pointer: (x, y, buttons) => event(EVENT_POINTER, x, y, buttons),
    wheel: (steps) => event(EVENT_WHEEL, steps, 0, 0),
    preferSize: (width, height) => {
      Atomics.store(eventRing, INPUT_EVENTS.WIDTH, width);
      Atomics.store(eventRing, INPUT_EVENTS.HEIGHT, height);
    },
    powerButton: () => raise(IRQ_POWER),
    ctrlAltDel: () => raise(IRQ_CTRL_ALT_DEL),
    stop: () => end("stopped"),
    suspend: () =>
      new Promise((resolve) => {
        if (o.saveTo === undefined) return resolve({ ok: false, why: "the machine has nowhere to save its state" });
        saving = resolve;
        raise(IRQ_SUSPEND);
      }),
  };
}

/** Atomics.waitAsync (ES2024; the page's types are ES2023's) */
type WaitAsync = (
  array: Int32Array,
  index: number,
  value: number,
  timeout: number,
) => { async: false; value: string } | { async: true; value: Promise<string> };

/**
 * Start one of the machine's threads: in a browser a Web Worker, each written as `new Worker(new URL(...))` so that the
 * page's bundler compiles its script and what it imports (a URL handed elsewhere is copied as it is: TypeScript the
 * browser cannot run); where `spawn` is given (Node.js), its own.
 */
function thread(o: BootOptions, script: Script): Thread {
  if (o.spawn !== undefined) return o.spawn(script);
  switch (script) {
    case "cpu":
      return new Worker(new URL("./cpu.ts", import.meta.url), { type: "module" });
    case "watcher":
      return new Worker(new URL("./watcher.ts", import.meta.url), { type: "module" });
    case "helper":
      return new Worker(new URL("./helper.ts", import.meta.url), { type: "module" });
    case "disk":
      return new Worker(new URL("./disk.ts", import.meta.url), { type: "module" });
    case "net":
      return new Worker(new URL("./net.ts", import.meta.url), { type: "module" });
    case "screen":
      return new Worker(new URL("./screen.ts", import.meta.url), { type: "module" });
  }
}

/** Pieces one after another, each its length (32-bit little-endian) and bytes. */
function pack(pieces: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(pieces.reduce((n, p) => n + 4 + p.length, 0));
  const view = new DataView(out.buffer);
  let at = 0;
  for (const p of pieces) {
    view.setUint32(at, p.length, true);
    out.set(p, at + 4);
    at += 4 + p.length;
  }
  return out;
}
