// What the PC and light machines share: a machine as it is driven, its configuration, the machine kinds, the places of
// its files and how a thread opens them, downloads through the relay, the guest agent's bytes.

export * from "./agent.ts";
export * from "./config.ts";
export * from "./download.ts";
export * from "./machine.ts";
export * from "./network.ts";
export * from "./portal.ts";
export * from "./remote.ts";
export type { RelaySettings } from "./relay.ts";
export * from "./screen.ts";
export { type FileAt, FileInUseError, type OpenOptions, file, openFile, opfs, releaseLocks } from "./file.ts";
export type { Drives, ImageBelow, ImagePlace, MachinePlaces } from "./places.ts";
export * from "./storage.ts";
export { SUSPEND_FILES } from "./places.ts";
export { checkUrlThroughRelay, fetchThroughRelay, testRelay } from "./downloads.ts";
export {
  type KindFiles,
  type LightFiles,
  type MachineFiles,
  type MachineKind,
  kindFiles,
  kindOf,
  lightFiles,
  loadLightKinds,
  loadMachineKinds,
  machineFiles,
} from "./machines.ts";
