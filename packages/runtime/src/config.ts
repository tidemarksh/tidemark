// The configuration of a machine, as the user chose it.
//
// Only the user's choices are saved. Defaults are applied when a machine starts, so that a product update can change
// a default without rewriting saved machines. The authoritative shape will be defined by the Rust side
// (crates/machine), which builds a machine from it; this TypeScript shape is the first version of it.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const VM_CONFIG_VERSION = 6;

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
 * Boot a Linux kernel directly instead of through the firmware: the kernel and the initial RAM disk (ids of boot files
 * in the store) are given the command line.
 */
export interface KernelBoot {
  kernel: string;
  /** null: no initial RAM disk. */
  initrd: string | null;
  cmdline: string;
}

/**
 * What cloud-init is given at the first boot (`design/cloudimage-ja.md` 3.4): one user, with a password (kept only as
 * its SHA-512 crypt hash) and SSH public keys.
 */
export interface CloudInit {
  user: string;
  /** null: no password (the user logs in with a key) */
  passwordHash: string | null;
  sshKeys: string[];
  /** The user's own files, passed as they are, instead of what the fields above make (as Proxmox's `cicustom`);
   *  null: made from the fields (user-data, meta-data) or not passed (network-config, vendor-data). */
  custom: CloudInitCustom;
}

/** The seed's files the user may write: their names on the seed disk. */
export const CLOUD_INIT_FILES = {
  userData: "user-data",
  metaData: "meta-data",
  networkConfig: "network-config",
  vendorData: "vendor-data",
} as const;
export type CloudInitCustom = { -readonly [K in keyof typeof CLOUD_INIT_FILES]: string | null };
export const NO_CUSTOM_FILES: CloudInitCustom = {
  userData: null,
  metaData: null,
  networkConfig: null,
  vendorData: null,
};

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
  /** Network cards, in the order the guest sees them (eth0, eth1, ...). */
  nics: Nic[];
  display: DisplayMode;
  /** null: boot through the firmware. */
  kernelBoot: KernelBoot | null;
  /** null: no cloud-init seed disk. */
  cloudInit: CloudInit | null;
  notes: string;
}

export const LIMITS = {
  nameLength: 64,
  minCpus: 1,
  maxCpus: 64,
  minMemoryMib: 64,
  maxNics: 8,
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
    nics: [],
    display: "screen",
    kernelBoot: null,
    cloudInit: null,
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
  if (config.disks.length === 0 && !hasIso && config.kernelBoot === null) {
    errors.push("The machine has nothing to boot: attach a disk or an ISO, or boot a kernel directly.");
  }
  if (config.kernelBoot !== null && config.kernelBoot.kernel === "") errors.push("Choose the kernel to boot.");
  // (the fields are checked only when they make the user-data: the user's own user-data is not looked into)
  if (config.cloudInit !== null && config.cloudInit.custom.userData === null) {
    const { user, passwordHash, sshKeys } = config.cloudInit;
    if (!USER_PATTERN.test(user)) {
      errors.push("The user name must start with a lowercase letter and have only lowercase letters, digits, - and _.");
    }
    if (passwordHash === null && sshKeys.length === 0) {
      errors.push("Give the user a password or an SSH key: without either, nobody can log in.");
    }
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

const MAC_PATTERN = /^[0-9a-f]{2}(:[0-9a-f]{2}){5}$/;
/** A user name Debian and Ubuntu accept (`adduser`'s default rule), at most 32 characters. */
const USER_PATTERN = /^[a-z][a-z0-9_-]{0,31}$/;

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

/** The shape saved by version 4, before cloud-init. */
/** The shape saved by version 5, whose cloud-init had no files of the user's own. */
type VmConfigV5 = Omit<VmConfig, "version" | "cloudInit"> & {
  version: 5;
  cloudInit: Omit<CloudInit, "custom"> | null;
};

/** The shape saved by version 4, before cloud-init. */
type VmConfigV4 = Omit<VmConfig, "version" | "cloudInit"> & { version: 4 };

/** The shape saved by version 3, whose kernel boot read the kernel and initrd from URLs, and which had disks from URLs. */
type VmConfigV3 = Omit<VmConfigV4, "version" | "kernelBoot"> & {
  version: 3;
  diskUrls: string[];
  kernelBoot: { kernel: string; initrd: string; cmdline: string } | null;
};

/** The shape saved by version 2, before kernel boot. */
type VmConfigV2 = Omit<VmConfigV4, "version" | "kernelBoot"> & { version: 2 };

/** The shape saved by version 1, which had one network setting instead of cards. */
type VmConfigV1 = Omit<VmConfigV2, "version" | "nics"> & { version: 1; network: "none" | "local" | "relay" };

/**
 * A saved configuration in the current shape. Version 1 had a single network setting ("none", "local" or "relay"):
 * a machine that had a network gets one card on `defaultNetwork`. Version 2 had no kernel boot. Version 3 booted
 * kernels and attached disks from URLs, which no longer exist: such a machine boots through the firmware again, and
 * its kernel and initrd are chosen anew among the boot files. Version 4 had no cloud-init.
 */
export function migrateVmConfig(
  saved: VmConfig | VmConfigV5 | VmConfigV4 | VmConfigV3 | VmConfigV2 | VmConfigV1,
  defaultNetwork: string,
  takenMacs: string[],
): VmConfig {
  if (saved.version === VM_CONFIG_VERSION) return saved;
  if (saved.version === 5) {
    const ci = saved.cloudInit;
    return {
      ...saved,
      version: VM_CONFIG_VERSION,
      cloudInit: ci === null ? null : { ...ci, custom: { ...NO_CUSTOM_FILES } },
    };
  }
  const v4 = toV4(saved, defaultNetwork, takenMacs);
  return { ...v4, version: VM_CONFIG_VERSION, cloudInit: null };
}

function toV4(
  saved: VmConfigV4 | VmConfigV3 | VmConfigV2 | VmConfigV1,
  defaultNetwork: string,
  takenMacs: string[],
): VmConfigV4 {
  if (saved.version === 4) return saved;
  if (saved.version === 3) {
    const { diskUrls: _urls, kernelBoot: _boot, ...rest } = saved;
    return { ...rest, version: 4, kernelBoot: null };
  }
  if (saved.version === 2) return { ...saved, version: 4, kernelBoot: null };
  const { network, ...rest } = saved;
  return {
    ...rest,
    version: 4,
    nics: network === "none" ? [] : [{ network: defaultNetwork, mac: newMac(takenMacs) }],
    kernelBoot: null,
  };
}

/**
 * The files of the cloud-init seed disk ("NoCloud", `design/cloudimage-ja.md` 3.4). The user's own files go as they
 * are. Otherwise `meta-data` names the machine (its id is the instance id, so cloud-init sets the machine up once)
 * and `user-data` makes the user of the fields; `network-config` and `vendor-data` go only when the user wrote them.
 */
export function cloudInitFiles(config: VmConfig): { name: string; data: string }[] {
  const ci = config.cloudInit;
  if (ci === null) return [];
  const made = madeCloudInitFiles(config, ci);
  const custom = ci.custom;
  const files: { name: string; data: string }[] = [
    { name: CLOUD_INIT_FILES.metaData, data: custom.metaData ?? made.metaData },
    { name: CLOUD_INIT_FILES.userData, data: custom.userData ?? made.userData },
  ];
  if (custom.networkConfig !== null) files.push({ name: CLOUD_INIT_FILES.networkConfig, data: custom.networkConfig });
  if (custom.vendorData !== null) files.push({ name: CLOUD_INIT_FILES.vendorData, data: custom.vendorData });
  return files;
}

/** The meta-data and user-data the fields make (what a file of the user's own starts from). */
export function madeCloudInitFiles(config: VmConfig, ci: CloudInit): { metaData: string; userData: string } {
  const quote = (text: string) => JSON.stringify(text);
  const hostname =
    config.name
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "machine";
  const meta = `instance-id: ${quote(config.id)}\nlocal-hostname: ${quote(hostname)}\n`;
  const lines = [
    "#cloud-config",
    "users:",
    `  - name: ${quote(ci.user)}`,
    "    shell: /bin/bash",
    // (sudo through its own rule, not a group: group names differ between distributions)
    '    sudo: "ALL=(ALL) NOPASSWD:ALL"',
    `    lock_passwd: ${ci.passwordHash === null}`,
  ];
  if (ci.passwordHash !== null) lines.push(`    hashed_passwd: ${quote(ci.passwordHash)}`);
  if (ci.sshKeys.length > 0) {
    lines.push("    ssh_authorized_keys:");
    for (const key of ci.sshKeys) lines.push(`      - ${quote(key)}`);
  }
  lines.push("ssh_pwauth: false", "");
  return { metaData: meta, userData: lines.join("\n") };
}
