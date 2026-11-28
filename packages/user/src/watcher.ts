// The watcher: a thread that raises each CPU's timer interrupt when its deadline comes (the kernel writes the deadline
// into the CPU's area: arch/wasm/kernel/time.c), and wakes the CPU if it waits for one (arch/wasm/kernel/irq.c). It
// sleeps until the nearest deadline, or until the kernel changes one.
import { AREA_BYTES, AREA_DEADLINE, AREA_PENDING, IRQ_TIMER, NO_DEADLINE, type WatcherStart, clock } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
port.listen((m) => {
  if ((m as WatcherStart).kind === "start") watch(m as WatcherStart);
});

function watch(s: WatcherStart) {
  const now = clock(s.origin);
  const buffer = s.memory.buffer;
  const changed = new Int32Array(buffer, s.changed, 1);
  const cpus = Array.from({ length: s.cpus }, (_, k) => ({
    pending: new Int32Array(buffer, s.areas + k * AREA_BYTES + AREA_PENDING, 1),
    deadline: new BigUint64Array(buffer, s.areas + k * AREA_BYTES + AREA_DEADLINE, 1),
  }));
  for (;;) {
    const seen = Atomics.load(changed, 0);
    const t = now();
    let next = NO_DEADLINE;
    for (const cpu of cpus) {
      const due = Atomics.load(cpu.deadline, 0);
      if (due === NO_DEADLINE) continue;
      if (due <= t) {
        // (unless the kernel set another deadline meanwhile)
        if (Atomics.compareExchange(cpu.deadline, 0, due, NO_DEADLINE) === due) {
          Atomics.or(cpu.pending, 0, IRQ_TIMER);
          Atomics.notify(cpu.pending, 0);
        }
      } else if (due < next) {
        next = due;
      }
    }
    Atomics.wait(changed, 0, seen, next === NO_DEADLINE ? Infinity : Number(next - t) / 1e6);
  }
}
