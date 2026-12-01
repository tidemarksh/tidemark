// Tidemark's SDK in a page: machines (made from images and files at places in the origin's private file system),
// their screens and terminals, their ports, commands and files in the guest, and their events. The same machines as
// in a Node.js program (the entry for Node.js): only the places and the network differ.

import { makeMachine } from "./machine.ts";
import { preparedOptions } from "./prepared.ts";
import type { Machine, MachineOptions, NetOptions } from "./types.ts";
import { webPlatform } from "./web-platform.ts";

export { Agent, AgentError, type AgentPort, type ExecOptions, type ExecResult } from "./agent.ts";
export { type FileAt, type GuestConnection, opfs } from "@tidemarksh/machine";
export type {
  CloudInitOptions,
  DiskOption,
  DiskOptions,
  GuestPort,
  ImageSource,
  Machine,
  MachineEvents,
  MachineKind,
  MachineOptions,
  MachineState,
  NetOptions,
  Snapshot,
  TerminalLike,
} from "./types.ts";
export { type GuestWebSocket, connectWebSocket } from "./websocket.ts";

/** A machine made from `options`, in this page's workers (not started). */
export function createMachine(options: MachineOptions): Promise<Machine> {
  return makeMachine(webPlatform, options);
}

/** The options of a machine that goes on from the machine prepared at `url` (`tidemark prepare`). */
export function prepared(url: string, more: { net?: NetOptions; assets?: string } = {}): Promise<MachineOptions> {
  return preparedOptions(webPlatform, url, more);
}
