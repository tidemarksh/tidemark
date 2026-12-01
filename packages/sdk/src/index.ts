// Tidemark's SDK in a page: machines (made from images and files at places in the origin's private file system),
// their screens and terminals, their ports, commands and files in the guest, and their events. The same machines as
// in a Node.js program (the entry for Node.js): only the places and the network differ.

import { makeMachine } from "./machine.ts";
import { piecesFor } from "./pieces.ts";
import { preparedOptions } from "./prepared.ts";
import type { Machine, MachineOptions, NetOptions } from "./types.ts";
import { webPlatform } from "./web-platform.ts";

export { Agent, AgentError, type AgentPort, type ExecOptions, type ExecResult } from "./agent.ts";
export { type FileAt, type GuestConnection, opfs } from "@tidemarksh/machine";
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
} from "./types.ts";
export { type GuestWebSocket, connectWebSocket } from "./websocket.ts";
export type { DiskTools, MachineKind as KindInfo, RawTarget, Relay, UrlCheck } from "./pieces.ts";
export type { BootDevice, FwCfgItem, RelayLink } from "@tidemarksh/machine";
export {
  DEFAULT_PORTAL_SITE,
  type Portal,
  type PortalOptions,
  type PortalSite,
  openPortal,
  portalBridge,
} from "./portal.ts";

export const { listKinds, diskTools, testRelay, checkUrl, checkUrlThroughRelay, fetchThroughRelay } =
  piecesFor(webPlatform);

/** A machine made from `options`, in this page's workers (not started). */
export function createMachine(options: MachineOptions): Promise<Machine> {
  return makeMachine(webPlatform, options);
}

/** The options of a machine that goes on from the machine prepared at `url` (`tidemark prepare`). */
export function prepared(url: string, more: { net?: NetOptions; assets?: string } = {}): Promise<MachineOptions> {
  return preparedOptions(webPlatform, url, more);
}
