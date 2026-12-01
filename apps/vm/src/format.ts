import { type MachineState } from "@tidemarksh/sdk";
import { type Nic } from "./store/config.ts";
import { type NetworkSummary } from "./store/store.ts";

const UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];

export function formatBytes(bytes: number | undefined): string {
  if (bytes === undefined) return "-";
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit === 0 ? value : value.toFixed(1)} ${UNITS[unit]}`;
}

export function formatDate(iso: string | null | undefined): string {
  if (!iso) return "-";
  return new Date(iso).toLocaleString();
}

export const STATE_LABELS: Record<MachineState, string> = {
  stopped: "Stopped",
  starting: "Starting",
  running: "Running",
  paused: "Paused",
  suspending: "Suspending",
  suspended: "Suspended",
  stopping: "Shutting down",
  error: "Error",
};

/** The name of the tab a machine runs in: opening it again brings that tab forward. */
export function machineTabName(id: string): string {
  return `tidemark-machine-${id}`;
}

/** What the machine tab's address carries when it is to start the machine (it takes it away once read). */
export const START_ASKED = "start";

/**
 * Open the machine's tab, or bring it forward: its console. The machine is not started unless `start` is asked; then
 * the tab starts it (a tab already open sees its address change and starts it too).
 */
export function openMachineTab(id: string, options: { start?: boolean } = {}): void {
  window.open(`#/machine/${id}${options.start ? `?${START_ASKED}` : ""}`, machineTabName(id));
}

export const GIB = 2 ** 30;

/** The name of a network, by id. */
export function networkName(networks: NetworkSummary[], id: string): string {
  return networks.find((network) => network.config.id === id)?.config.name ?? "Missing network";
}

/** A machine's network cards as text: the names of the networks they are plugged into. */
export function nicsText(nics: Nic[], networks: NetworkSummary[]): string {
  return nics.length === 0 ? "No network" : nics.map((nic) => networkName(networks, nic.network)).join(", ");
}

export const SHUT_DOWN_HINT = "Press the power button: the guest shuts itself down.";
export const POWER_OFF_HINT = "Stop at once, as if the power cord were pulled.";

/** A short machine name from an ISO's file name: its first word and major version ("debian-13.2.0-amd64.iso" → "debian-13"). */
export function nameFromIso(fileName: string): string {
  const base = fileName.replace(/\.iso$/i, "").toLowerCase();
  const match = /^([a-z]+)(?:[-_ ]v?(\d+))?/.exec(base);
  if (match === null) return "";
  return match[2] === undefined ? match[1] : `${match[1]}-${match[2]}`;
}

/** `name`, or `name-2`, `name-3`, ... when it is taken (names compare without case). */
export function uniqueName(name: string, taken: string[]): string {
  const used = new Set(taken.map((other) => other.trim().toLowerCase()));
  if (!used.has(name)) return name;
  for (let n = 2; ; n++) if (!used.has(`${name}-${n}`)) return `${name}-${n}`;
}
