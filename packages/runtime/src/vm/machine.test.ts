import { describe, expect, it } from "vite-plus/test";

import { newVmConfig } from "../config.ts";
import { VmMachine } from "./machine.ts";

describe("VmMachine", () => {
  it("refuses memory the engine cannot hold, before it loads anything", async () => {
    const config = {
      ...newVmConfig("vm-1", "big"),
      memoryMib: 4096,
      kernelBoot: { kernel: "/vmlinuz", initrd: "", cmdline: "" },
    };
    const machine = new VmMachine(config, "/tidemark.wasm");
    const log: string[] = [];
    machine.onLog((line) => log.push(line));
    await machine.start();
    expect(machine.state).toBe("error");
    expect(log[0]).toBe("The machine has 4096 MiB of memory; it can have at most 2047 MiB for now.");
  });
});
