// Tidemark's SDK: machines in a page or in Node.js, their screens and terminals, their ports, commands and files in
// the guest, and their events.

export { Agent, AgentError, type AgentPort, type ExecOptions, type ExecResult } from "./agent.ts";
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
  PreparedOptions,
  TerminalLike,
} from "./types.ts";
export { createMachine } from "./browser.ts";
export { type GuestWebSocket, connectWebSocket } from "./websocket.ts";
