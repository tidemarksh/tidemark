// The watcher: a thread that raises each CPU's timer interrupt when its deadline comes (the kernel writes the deadline
// into the CPU's area: arch/wasm/kernel/time.c), wakes the CPU if it waits for one (arch/wasm/kernel/irq.c), and stops
// the CPU's program if one runs (the engine's kick: the kernel then takes the interrupt). It sleeps until the nearest
// deadline, or until the kernel changes one; when the page pauses the machine, it stops every CPU's program.
import { EngineThread } from "@tidemarksh/engine";
import {
  AREA_BYTES,
  AREA_DEADLINE,
  AREA_PENDING,
  IRQ_PAUSE,
  IRQ_TIMER,
  NO_DEADLINE,
  type WatcherStart,
  clock,
} from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
port.listen((m) => {
  if ((m as WatcherStart).kind === "start") watch(m as WatcherStart);
});

/** `tm_vcpu_kick`'s reason: stop at the next instruction boundary. */
const KICK_STOP = 1;

function watch(s: WatcherStart) {
  const now = clock(s.origin, s.stood);
  const buffer = s.memory.buffer;
  const engine = new EngineThread(s.engine.module, s.engineMemory, s.memory, s.engine.shared, s.room, [], (text) =>
    port.post({ kind: "log", text }),
  );
  const kick = engine.exports.tm_vcpu_kick as (k: number, reason: number) => void;
  const changed = new Int32Array(buffer, s.changed, 1);
  const cpus = Array.from({ length: s.cpus }, (_, k) => ({
    pending: new Int32Array(buffer, s.areas + k * AREA_BYTES + AREA_PENDING, 1),
    deadline: new BigUint64Array(buffer, s.areas + k * AREA_BYTES + AREA_DEADLINE, 1),
  }));
  for (;;) {
    const seen = Atomics.load(changed, 0);
    const t = now();
    let next = NO_DEADLINE;
    for (const [k, cpu] of cpus.entries()) {
      // (the page's Pause: the CPU's program stops now, not at its next timer, which a paused clock does not bring)
      if (Atomics.load(cpu.pending, 0) & IRQ_PAUSE) kick(k, KICK_STOP);
      const due = Atomics.load(cpu.deadline, 0);
      if (due === NO_DEADLINE) continue;
      if (due <= t) {
        // (unless the kernel set another deadline meanwhile)
        if (Atomics.compareExchange(cpu.deadline, 0, due, NO_DEADLINE) === due) {
          Atomics.or(cpu.pending, 0, IRQ_TIMER);
          Atomics.notify(cpu.pending, 0);
          kick(k, KICK_STOP);
        }
      } else if (due < next) {
        next = due;
      }
    }
    Atomics.wait(changed, 0, seen, next === NO_DEADLINE ? Infinity : Number(next - t) / 1e6);
  }
}
