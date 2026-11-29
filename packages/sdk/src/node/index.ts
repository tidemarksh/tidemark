// The SDK in a Node.js program: light machines, and what every machine has.

export { Agent, AgentError, type AgentPort, type ExecOptions, type ExecResult } from "../agent.ts";
export type { GuestConnection } from "@tidemarksh/machine";
export type {
  CloudInitOptions,
  DiskOptions,
  DiskSource,
  GuestPort,
  Machine,
  MachineEvents,
  MachineKind,
  MachineOptions,
  MachineState,
  TerminalLike,
} from "../types.ts";
export { createMachine } from "./machine.ts";
export { type GuestWebSocket, connectWebSocket } from "../websocket.ts";
