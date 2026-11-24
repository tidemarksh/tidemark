import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { newVmConfig } from "./config.ts";
import { FakeMachine, type MachineState } from "./machine.ts";
import { FULL_KIND } from "./test-kinds.ts";

const decoder = new TextDecoder();
const encoder = new TextEncoder();

function startedMachine() {
  const machine = new FakeMachine(newVmConfig("vm-1", "debian", FULL_KIND));
  const states: MachineState[] = [];
  let output = "";
  machine.onState((state) => states.push(state));
  machine.console.onOutput((bytes) => (output += decoder.decode(bytes)));
  return { machine, states, output: () => output };
}

describe("FakeMachine", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("boots, echoes typing and answers commands", async () => {
    const { machine, states, output } = startedMachine();
    await machine.start();
    await vi.runAllTimersAsync();
    expect(states).toEqual(["starting", "running"]);
    expect(output()).toContain('Tidemark fake machine "debian"');

    machine.console.resize(120, 40);
    machine.console.write(encoder.encode("size\r"));
    expect(output()).toContain("size\r\n120x40\r\n");
  });

  it("shuts down on the power button and stops at once on power off", async () => {
    const { machine, states } = startedMachine();
    await machine.start();
    await vi.runAllTimersAsync();
    machine.powerButton();
    await vi.runAllTimersAsync();
    expect(states.slice(-2)).toEqual(["stopping", "stopped"]);

    await machine.start();
    await vi.runAllTimersAsync();
    machine.powerOff();
    expect(machine.state).toBe("stopped");
  });

  it("pauses, resumes and suspends", async () => {
    const { machine, states } = startedMachine();
    await machine.start();
    await vi.runAllTimersAsync();
    machine.pause();
    machine.resume();
    const suspended = machine.suspend();
    await vi.runAllTimersAsync();
    await suspended;
    expect(states.slice(2)).toEqual(["paused", "running", "suspending", "suspended"]);
  });
});
