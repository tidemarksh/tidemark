// A thread of the engine's own: the one that translates (`tm_translate`, for as long as the machine runs), or one of
// those that compile translated code ahead of the processors (`compileAhead`), as the system product's machine has
// them (packages/runtime/src/vm/worker.ts).
import { EngineThread, compileAhead } from "@tidemarksh/engine";
import type { HelperStart } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
port.listen((m) => {
  const s = m as HelperStart;
  const log = (text: string) => port.post({ kind: "log", text });
  if (s.kind === "compiler") {
    void compileAhead({ n: s.n, memory: s.engineMemory, guest: s.guest, shared: s.engine.shared, mods: s.mods }, log);
  } else {
    const engine = new EngineThread(s.engine.module, s.engineMemory, s.guest, s.engine.shared, s.room, [], log);
    (engine.exports.tm_translate as () => void)();
  }
});
