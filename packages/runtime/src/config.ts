// The configuration of a machine, as the user chose it.
//
// Only the user's choices are saved. Defaults are applied when a machine starts, so that a product update can change
// a default without rewriting saved machines. The authoritative shape will be defined by the Rust side
// (crates/machine), which builds a machine from it; this TypeScript shape is the first version of it.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const VM_CONFIG_VERSION = 3;

/** The CPU models a machine can present: the x86-64 microarchitecture levels. */
export const CPU_MODELS = ["x86-64-v1", "x86-64-v2", "x86-64-v3", "x86-64-v4"] as const;
export type CpuModel = (typeof CPU_MODELS)[number];

/** CPU features outside the levels that a machine may add to its model. */
export const CPU_FEATURES = ["aes", "pclmulqdq", "sha"] as const;
export type CpuFeature = (typeof CPU_FEATURES)[number];

export type OsType = "linux" | "other";
export type Firmware = "uefi" | "bios";
/** A network card: the virtual network it is plugged into, and its MAC address (chosen once, never changed). */
export interface Nic {
  network: string;
  mac: string;
}
/** A graphical screen, or only the text terminal. */
export type DisplayMode = "screen" | "terminal";

/**
 * Boot a Linux kernel directly instead of through the firmware: the kernel and the initial RAM disk are read from
 * their URLs each time the machine starts, and given the command line.
 */
export interface KernelBoot {
  kernel: string;
  /** Empty: no initial RAM disk. */
  initrd: string;
  cmdline: string;
}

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
  /**
   * Disk images read from a URL as the guest needs them, never copied in. What the guest writes to them is kept in
   * memory and lost when the machine stops.
   */
  diskUrls: string[];
  /** CD/DVD drives; each holds the id of an ISO image, or nothing. */
  cdroms: (string | null)[];
  /** Network cards, in the order the guest sees them (eth0, eth1, ...). */
  nics: Nic[];
  display: DisplayMode;
  /** null: boot through the firmware. */
  kernelBoot: KernelBoot | null;
  notes: string;
}

export const LIMITS = {
  nameLength: 64,
  minCpus: 1,
  maxCpus: 64,
  minMemoryMib: 64,
  maxNics: 8,
  maxMemoryMib: 65536,
  /**
   * The most memory a machine that runs now can have: the engine keeps the guest's RAM as one allocation in its 32-bit
   * wasm memory, and an allocation is smaller than 2 GiB there (`MAX_RAM_MIB` in crates/wasm).
   */
  maxRunnableMemoryMib: 2047,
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
    diskUrls: [],
    nics: [],
    display: "screen",
    kernelBoot: null,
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
  /** Ids of the virtual networks that exist (a card must be plugged into one of them). */
  networkIds?: string[];
  /** MAC addresses of the other machines' cards (a MAC must be unique on this browser). */
  otherMacs?: string[];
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
  if (config.disks.length === 0 && config.diskUrls.length === 0 && !hasIso && config.kernelBoot === null) {
    errors.push("The machine has nothing to boot: attach a disk or an ISO, or boot a kernel directly.");
  }
  config.diskUrls.forEach((url, index) => {
    if (!isUrl(url)) errors.push(`Disk URL ${index + 1} is not a URL: "${url}".`);
  });
  if (config.kernelBoot !== null) {
    const boot = config.kernelBoot;
    if (Number.isInteger(memory) && memory > LIMITS.maxRunnableMemoryMib) {
      errors.push(
        `A machine that boots a kernel directly can have at most ${LIMITS.maxRunnableMemoryMib} MiB of memory for now.`,
      );
    }
    if (!isUrl(boot.kernel)) errors.push("Give the kernel's URL.");
    if (boot.initrd.trim() !== "" && !isUrl(boot.initrd))
      errors.push(`The initial RAM disk's URL is not a URL: "${boot.initrd}".`);
  }
  if (hasIso && memory < INSTALLER_MEMORY_MIB) {
    warnings.push(`Installers often need ${INSTALLER_MEMORY_MIB} MiB of memory or more to start.`);
  }

  if (config.nics.length > LIMITS.maxNics) errors.push(`A machine has at most ${LIMITS.maxNics} network cards.`);
  const macs = new Set<string>();
  config.nics.forEach((nic, index) => {
    const card = `Network card ${index + 1}`;
    if (context.networkIds !== undefined && !context.networkIds.includes(nic.network)) {
      errors.push(`${card} is plugged into a network that does not exist.`);
    }
    const mac = nic.mac.toLowerCase();
    if (!isMac(mac)) errors.push(`${card} has an invalid MAC address "${nic.mac}".`);
    else if (macs.has(mac) || context.otherMacs?.some((other) => other.toLowerCase() === mac)) {
      errors.push(`${card}'s MAC address ${nic.mac} is used by another card.`);
    }
    macs.add(mac);
  });

  return { errors, warnings };
}

/** An http(s) URL, or a path on this site (starting with "/"). */
function isUrl(text: string): boolean {
  const value = text.trim();
  if (value.startsWith("/")) return true;
  try {
    const url = new URL(value);
    return url.protocol === "http:" || url.protocol === "https:";
  } catch {
    return false;
  }
}

const MAC_PATTERN = /^[0-9a-f]{2}(:[0-9a-f]{2}){5}$/;

function isMac(mac: string): boolean {
  // Unicast: the lowest bit of the first byte is clear.
  return MAC_PATTERN.test(mac) && (Number.parseInt(mac.slice(0, 2), 16) & 1) === 0;
}

/**
 * A new MAC address: random, unicast and locally administered (the first byte is x2, x6, xA or xE), so it can never
 * be a real card's. `taken` lists addresses already in use.
 */
export function newMac(taken: string[]): string {
  const used = new Set(taken.map((mac) => mac.toLowerCase()));
  for (;;) {
    const bytes = crypto.getRandomValues(new Uint8Array(6));
    bytes[0] = (bytes[0] & 0xfc) | 0x02;
    const mac = [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join(":");
    if (!used.has(mac)) return mac;
  }
}

/** The shape saved by version 2, before kernel boot and disks from URLs. */
type VmConfigV2 = Omit<VmConfig, "version" | "diskUrls" | "kernelBoot"> & { version: 2 };

/** The shape saved by version 1, which had one network setting instead of cards. */
type VmConfigV1 = Omit<VmConfigV2, "version" | "nics"> & { version: 1; network: "none" | "local" | "relay" };

/**
 * A saved configuration in the current shape. Version 1 had a single network setting ("none", "local" or "relay"):
 * a machine that had a network gets one card on `defaultNetwork`. Version 2 had no kernel boot and no disks from
 * URLs.
 */
export function migrateVmConfig(
  saved: VmConfig | VmConfigV2 | VmConfigV1,
  defaultNetwork: string,
  takenMacs: string[],
): VmConfig {
  if (saved.version === VM_CONFIG_VERSION) return saved;
  let v2: VmConfigV2;
  if (saved.version === 1) {
    const { network, ...rest } = saved;
    v2 = {
      ...rest,
      version: 2,
      nics: network === "none" ? [] : [{ network: defaultNetwork, mac: newMac(takenMacs) }],
    };
  } else {
    v2 = saved;
  }
  return { ...v2, version: VM_CONFIG_VERSION, diskUrls: [], kernelBoot: null };
}
