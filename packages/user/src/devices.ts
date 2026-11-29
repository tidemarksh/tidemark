// The devices' module (crates/user/wasm) on a thread: its instance on its own memory and the guest's, with the
// engine's exports (to tell it of the devices' writes, and to stop a CPU's program for a device's message) and the
// page's functions: the log, waking a CPU that waits, and the disks' images (on the disks' thread only).
import { type ThreadRoom, enterRoom, guestUnreplaced } from "@tidemarksh/engine";
import type { ModuleParts } from "./shared.ts";

/** A disk image as the disks' thread reads and writes it, synchronously. */
export interface SyncFile {
  size(): number;
  read(offset: number, into: Uint8Array): boolean;
  write(offset: number, from: Uint8Array): boolean;
  truncate(size: number): boolean;
  flush(): boolean;
}

// (functions of the instance: the page's calls into the module)
export interface Devices {
  tm_alloc: (len: number) => number;
  tm_u_disk: (bytes: bigint) => void;
  tm_u_nic: (mac: number) => void;
  tm_u_seed: (at: number, len: number) => number;
  tm_u_make: (ram: bigint, cpus: number) => void;
  tm_u_cd: (bytes: bigint) => void;
  tm_u_screen: (threeD: number, pool: bigint) => void;
  tm_u_gpu_vulkan_link: () => number;
  tm_u_display: () => number;
  tm_u_screen_look: (width: number, height: number) => void;
  tm_u_gpu_link: () => number;
  tm_u_key: (bytes: number, len: number) => void;
  tm_u_pointer: (x: number, y: number, buttons: number) => void;
  tm_u_wheel: (steps: number) => void;
  tm_u_agent_room: () => number;
  tm_u_below: (storage: number, name: number, len: number) => void;
  tm_u_look: (now: number) => void;
  tm_u_agent_send: (at: number, len: number) => number;
  tm_u_agent_take: (at: number, cap: number) => number;
  tm_u_areas: (at: bigint) => void;
  tm_u_device_tree: (
    at: bigint,
    room: bigint,
    args: number,
    len: number,
    seed: number,
    seedLen: number,
    initrdStart: bigint,
    initrdEnd: bigint,
  ) => bigint;
  tm_u_mmio_read: WebAssembly.ExportValue;
  tm_u_mmio_write: WebAssembly.ExportValue;
  tm_u_run_disk: () => number;
  tm_u_save: () => number;
  tm_u_thaw: () => void;
  tm_u_saved: () => number;
  tm_u_restore: (at: number, len: number) => number;
}

/** The devices' module on this thread (`room`: this thread's; none: the first thread's, the module's own). */
export function devicesInstance(
  parts: ModuleParts,
  guest: WebAssembly.Memory,
  engine: WebAssembly.Exports,
  room: ThreadRoom | null,
  files: SyncFile[],
  log: (text: string) => void,
): { exports: Devices; raw: WebAssembly.Exports } {
  const memory = parts.memory;
  const bytes = (at: number, len: number) => new Uint8Array(memory.buffer, at >>> 0, len >>> 0);
  const file = (k: number) => {
    const f = files[k];
    if (!f) throw new Error(`the devices asked for disk image ${k}, which this thread does not have`);
    return f;
  };
  const host = {
    host_log: (at: number, len: number) => log(new TextDecoder().decode(bytes(at, len).slice())),
    // (the network's thread waits on a word of this module's: the cards sent frames)
    host_notify: (at: number) => void Atomics.notify(new Int32Array(memory.buffer), (at >>> 0) / 4),
    // (a CPU waits on its pending word: arch/wasm/kernel/irq.c)
    host_guest_notify: (at: bigint) => void Atomics.notify(new Int32Array(guest.buffer), Number(at) / 4),
    host_storage_size: (k: number) => (files[k] ? files[k].size() : -1),
    host_storage_read: (k: number, offset: number, at: number, len: number) =>
      file(k).read(offset, bytes(at, len)) ? 1 : 0,
    host_storage_write: (k: number, offset: number, at: number, len: number) =>
      file(k).write(offset, bytes(at, len)) ? 1 : 0,
    host_storage_set_size: (k: number, size: number) => (file(k).truncate(size) ? 1 : 0),
    host_storage_flush: (k: number) => (file(k).flush() ? 1 : 0),
  };
  const instance = new WebAssembly.Instance(parts.module, {
    env: { memory, guest, tm_guest_unreplaced: guestUnreplaced },
    host,
    engine,
  });
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  if (room !== null) enterRoom(instance.exports as Record<string, any>, room);
  return { exports: instance.exports as unknown as Devices, raw: instance.exports };
}
