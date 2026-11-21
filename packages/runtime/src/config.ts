// The configuration of a machine, as the user chose it.
//
// Only the user's choices are saved. Defaults are applied when a machine starts, so that a product update can change
// a default without rewriting saved machines. The authoritative shape will be defined by the Rust side
// (crates/machine), which builds a machine from it; this TypeScript shape is the first version of it.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const VM_CONFIG_VERSION = 1;

/** The CPU models a machine can present: the x86-64 microarchitecture levels. */
export const CPU_MODELS = ["x86-64-v1", "x86-64-v2", "x86-64-v3", "x86-64-v4"] as const;
export type CpuModel = (typeof CPU_MODELS)[number];

/** CPU features outside the levels that a machine may add to its model. */
export const CPU_FEATURES = ["aes", "pclmulqdq", "sha"] as const;
export type CpuFeature = (typeof CPU_FEATURES)[number];

export type OsType = "linux" | "other";
export type Firmware = "uefi" | "bios";
/** No network; machines of this browser on one shared segment; out to the internet through the relay. */
export type NetworkMode = "none" | "local" | "relay";
/** A graphical screen, or only the text terminal. */
export type DisplayMode = "screen" | "terminal";

export interface VmConfig {
  version: typeof VM_CONFIG_VERSION;
  id: string;
  name: string;
  osType: OsType;
  firmware: Firmware;
  cpu: { model: CpuModel; features: CpuFeature[]; count: number };
  memoryMib: number;
  /** Ids of disk images, in the order the guest sees them. */
  disks: string[];
  /** CD/DVD drives; each holds the id of an ISO image, or nothing. */
  cdroms: (string | null)[];
  network: NetworkMode;
  display: DisplayMode;
  notes: string;
}

export const LIMITS = {
  nameLength: 64,
  minCpus: 1,
  maxCpus: 64,
  minMemoryMib: 64,
  // The engine will narrow this to what the browser and the engine can hold; that limit is not known yet.
  maxMemoryMib: 65536,
} as const;

/** Installers commonly need this much memory to unpack their initial RAM disk. */
const INSTALLER_MEMORY_MIB = 2048;

/**
 * A new machine with the product's current defaults. The default CPU model is provisional: the requirements leave it
 * to be decided by measurement.
 */
export function newVmConfig(id: string, name: string): VmConfig {
  return {
    version: VM_CONFIG_VERSION,
    id,
    name,
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v2", features: [], count: 2 },
    memoryMib: 2048,
    disks: [],
    cdroms: [null],
    network: "none",
    display: "screen",
    notes: "",
  };
}

/** What a configuration is checked against besides itself. */
export interface ValidationContext {
  /** Names of the other machines (a name must be unique). */
  otherNames: string[];
  /** Hardware threads of this device, when the browser tells. */
  hostThreads?: number;
  /** Memory of this device in MiB, when the browser tells. */
  hostMemoryMib?: number;
}

export interface Validation {
  /** Problems that stop the machine from being saved or started. */
  errors: string[];
  /** Problems that let it start but are likely to make it fail later. */
  warnings: string[];
}

export function validateVmConfig(config: VmConfig, context: ValidationContext): Validation {
  const errors: string[] = [];
  const warnings: string[] = [];
  const name = config.name.trim();

  if (name === "") errors.push("The machine needs a name.");
  if (name.length > LIMITS.nameLength) errors.push(`The name is longer than ${LIMITS.nameLength} characters.`);
  if (context.otherNames.some((other) => other.trim().toLowerCase() === name.toLowerCase())) {
    errors.push(`Another machine is already called "${name}".`);
  }

  const cpus = config.cpu.count;
  if (!Number.isInteger(cpus) || cpus < LIMITS.minCpus || cpus > LIMITS.maxCpus) {
    errors.push(`The number of vCPUs must be a whole number from ${LIMITS.minCpus} to ${LIMITS.maxCpus}.`);
  } else if (context.hostThreads !== undefined && cpus > context.hostThreads) {
    warnings.push(`This device has ${context.hostThreads} hardware threads; ${cpus} vCPUs will compete for them.`);
  }

  const memory = config.memoryMib;
  if (!Number.isInteger(memory) || memory < LIMITS.minMemoryMib || memory > LIMITS.maxMemoryMib) {
    errors.push(`Memory must be a whole number of MiB from ${LIMITS.minMemoryMib} to ${LIMITS.maxMemoryMib}.`);
  } else if (context.hostMemoryMib !== undefined && memory > context.hostMemoryMib / 2) {
    warnings.push(`The machine asks for more than half of this device's memory (${context.hostMemoryMib} MiB).`);
  }

  const hasIso = config.cdroms.some((iso) => iso !== null);
  if (config.disks.length === 0 && !hasIso) {
    errors.push("The machine has nothing to boot: attach a disk or an ISO.");
  }
  if (hasIso && memory < INSTALLER_MEMORY_MIB) {
    warnings.push(`Installers often need ${INSTALLER_MEMORY_MIB} MiB of memory or more to start.`);
  }

  return { errors, warnings };
}
