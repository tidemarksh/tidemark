// What both products' machines share: a machine as the app drives one, its configuration, the machine kinds, this
// browser's machines, disks, networks and relay, downloads, files of the browser's storage, the guest agent's bytes.

export * from "./agent.ts";
export * from "./config.ts";
export * from "./directory.ts";
export * from "./download.ts";
export * from "./host.ts";
export * from "./machine.ts";
export * from "./network.ts";
export * from "./portal.ts";
export * from "./remote.ts";
export * from "./relay.ts";
export * from "./screen.ts";
export { type FileAt, FileInUseError, type OpenOptions, file, openFile, opfs, releaseLocks } from "./file.ts";
export { type Drives, type ImageBelow, type ImagePlace, type MachinePlaces, storePlaces } from "./places.ts";
export * from "./storage.ts";
export * from "./store.ts";
export * from "./tabs.ts";
export { checkUrlThroughRelay, downloadThroughRelay, fetchThroughRelay, testRelay } from "./downloads.ts";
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
