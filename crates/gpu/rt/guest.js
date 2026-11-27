// The guest's memory, as a renderer reaches it (crates/gpu/rt/src/wasm/guest.rs; design/memory-ja.md 0.2): the GPU
// worker gives each renderer module the VM's guest memory (64-bit) as Module.guestMemory. A place there comes as two
// 32-bit halves. Every buffer is taken as it is now: the VM grows its memories (a shared memory that grew has a new,
// longer buffer).
addToLibrary({
  $tmGuestAt: (lo, hi) => (lo >>> 0) + (hi >>> 0) * 4294967296,
  tm_gpu_guest_read__deps: ["$tmGuestAt"],
  tm_gpu_guest_read__sig: "vpiip",
  tm_gpu_guest_read: (dst, lo, hi, len) => {
    const n = len >>> 0;
    new Uint8Array(wasmMemory.buffer, dst >>> 0, n).set(
      new Uint8Array(Module["guestMemory"].buffer, tmGuestAt(lo, hi), n),
    );
  },
  tm_gpu_guest_write__deps: ["$tmGuestAt"],
  tm_gpu_guest_write__sig: "viipp",
  tm_gpu_guest_write: (lo, hi, src, len) => {
    const n = len >>> 0;
    new Uint8Array(Module["guestMemory"].buffer, tmGuestAt(lo, hi), n).set(
      new Uint8Array(wasmMemory.buffer, src >>> 0, n),
    );
  },
  tm_gpu_guest_zero__deps: ["$tmGuestAt"],
  tm_gpu_guest_zero__sig: "viiii",
  tm_gpu_guest_zero: (lo, hi, lenLo, lenHi) => {
    new Uint8Array(Module["guestMemory"].buffer, tmGuestAt(lo, hi), tmGuestAt(lenLo, lenHi)).fill(0);
  },
  tm_gpu_guest_load32__deps: ["$tmGuestAt"],
  tm_gpu_guest_load32__sig: "iii",
  tm_gpu_guest_load32: (lo, hi) => Atomics.load(new Int32Array(Module["guestMemory"].buffer), tmGuestAt(lo, hi) / 4),
  tm_gpu_guest_store32__deps: ["$tmGuestAt"],
  tm_gpu_guest_store32__sig: "viii",
  tm_gpu_guest_store32: (lo, hi, v) => {
    Atomics.store(new Int32Array(Module["guestMemory"].buffer), tmGuestAt(lo, hi) / 4, v);
  },
  tm_gpu_guest_and32__deps: ["$tmGuestAt"],
  tm_gpu_guest_and32__sig: "iiii",
  tm_gpu_guest_and32: (lo, hi, mask) =>
    Atomics.and(new Int32Array(Module["guestMemory"].buffer), tmGuestAt(lo, hi) / 4, mask),
  tm_gpu_guest_or32__deps: ["$tmGuestAt"],
  tm_gpu_guest_or32__sig: "iiii",
  tm_gpu_guest_or32: (lo, hi, mask) =>
    Atomics.or(new Int32Array(Module["guestMemory"].buffer), tmGuestAt(lo, hi) / 4, mask),
});
