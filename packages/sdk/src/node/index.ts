// Tidemark's SDK in a Node.js program: the same machines as in a page (PC machines and light machines), their disks
// files of the file system, their threads worker_threads, their network the host's sockets unless a relay or none is
// named.

import { makeMachine } from "../machine.ts";
import { piecesFor } from "../pieces.ts";
import { preparedOptions } from "../prepared.ts";
import type { Machine, MachineOptions, NetOptions } from "../types.ts";
import { nodePlatform } from "./platform.ts";

export { Agent, AgentError, type AgentPort, type ExecOptions, type ExecResult } from "../agent.ts";
export { type FileAt, type GuestConnection, type GuestDatagrams, file } from "@tidemarksh/machine";
export type {
  CloudInitOptions,
  DiskFile,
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
  NetworkOptions,
  Snapshot,
  TerminalLike,
} from "../types.ts";
export { type GuestWebSocket, connectWebSocket } from "../websocket.ts";
export type { DiskTools, MachineKind as KindInfo, RawTarget, Relay, UrlCheck } from "../pieces.ts";
export type { BootDevice, FwCfgItem, RelayLink } from "@tidemarksh/machine";

export const { listKinds, diskTools, testRelay, checkUrl, checkUrlThroughRelay, fetchThroughRelay } =
  piecesFor(nodePlatform);

/** A machine made from `options`, in this program's threads (not started). */
export function createMachine(options: MachineOptions): Promise<Machine> {
  return makeMachine(nodePlatform, options);
}

/** The options of a machine that goes on from the machine prepared at `url` (`tidemark prepare`). */
export function prepared(url: string, more: { net?: NetOptions; assets?: string } = {}): Promise<MachineOptions> {
  return preparedOptions(nodePlatform, url, more);
}
