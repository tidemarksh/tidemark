// The configuration of a machine, as the user chose it.
//
// Only the user's choices are saved. Defaults are applied when a machine starts, so that a product update can change
// a default without rewriting saved machines. The authoritative shape will be defined by the Rust side
// (crates/system/machine), which builds a machine from it; this TypeScript shape is the first version of it.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const VM_CONFIG_VERSION = 11;

import type { KindInfo as MachineKind } from "@tidemarksh/sdk";

export type OsType = "linux" | "other";
export type Firmware = "uefi" | "bios";
/** A network card: the virtual network it is plugged into, and its MAC address (chosen once, never changed). */
export interface Nic {
  network: string;
  mac: string;
}
/** A graphical screen, or only the text terminal. */
export type DisplayMode = "screen" | "terminal";

/** The display device of a machine with a screen, as Proxmox VE's `vga` (`std`, `virtio` or `virtio-gl`): the standard
 *  VGA, a virtio GPU (its driver sets the screen's size to the window's by itself, and draws a cursor of its own), or
 *  a virtio GPU with 3D (VirGL: the guest's OpenGL drawn by the browser's WebGL2). */
export const SCREEN_DEVICES = ["vga", "virtio", "virgl"] as const;
export type ScreenDevice = (typeof SCREEN_DEVICES)[number];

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
 * What cloud-init is given at the first boot: one user, with a password (kept only as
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
  /** The machine kind (`MachineKind.kind`, `<instruction set>-<QEMU's name of the machine>`), or a name it had before
   *  (`MachineKind.formerly`). "" in a machine saved before kinds were stored: the first kind. */
  machine: string;
  osType: OsType;
  /** (a light kind has none, and does not read it: its usual value stays, the one a PC kind starts with) */
  firmware: Firmware;
  /** a CPU model and features of the kind's (`MachineKind.cpuModels`, `cpuFeatures`) */
  cpu: { model: string; features: string[]; count: number };
  memoryMib: number;
  /** Ids of disk images, in the order the guest sees them. */
  disks: string[];
  /** CD/DVD drives; each holds the id of an ISO image, or nothing. */
  cdroms: (string | null)[];
  /** Network cards, in the order the guest sees them (eth0, eth1, ...). */
  nics: Nic[];
  display: DisplayMode;
  /** The display device, when `display` is "screen" (of the kind's `screens`: a light kind's are VirtIO-GPU and the
   *  VirGL GPU). */
  screenDevice: ScreenDevice;
  /** null: boot through the firmware. */
  kernelBoot: KernelBoot | null;
  /** null: no cloud-init seed disk. */
  cloudInit: CloudInit | null;
  /** What the guest is given through the firmware's interfaces, as QEMU's `-fw_cfg name=…,string=…` (Ignition reads
   *  `opt/com.coreos/config`, systemd `opt/io.systemd.credentials/<name>`) and `-smbios type=11,value=…` (systemd's
   *  `io.systemd.credential:<name>=<value>`) give it. Passed as written. */
  fwCfg: FwCfgItem[];
  smbiosStrings: string[];
  /** What the firmware tries to boot from, in order (the fw_cfg `bootorder`). Each kind
   *  once; a kind left out is not tried. */
  bootOrder: BootDevice[];
  notes: string;
}

export const BOOT_DEVICES = ["disk", "cdrom", "network"] as const;
export type BootDevice = (typeof BOOT_DEVICES)[number];
/** As Proxmox VE: the disks, then the CD/DVD drives, then the network. */
export const DEFAULT_BOOT_ORDER: BootDevice[] = ["disk", "cdrom", "network"];

/** A fw_cfg file the user gives the guest: its name (QEMU keeps `opt/…` for users; at most 55 bytes) and contents. */
export interface FwCfgItem {
  name: string;
  text: string;
}

/** The longest fw_cfg file name (the directory's entry holds 56 bytes with the ending NUL). */
export const FW_CFG_NAME_BYTES = 55;

export const LIMITS = {
  nameLength: 64,
  minCpus: 1,
  maxCpus: 64,
  minMemoryMib: 64,
  maxNics: 8,
  // (the PCI slots the machine keeps for them)
  maxDisks: 6,
  maxCdroms: 6,
  // The engine will narrow this to what the browser and the engine can hold; that limit is not known yet.
  maxMemoryMib: 65536,
} as const;

/** Installers commonly need this much memory to unpack their initial RAM disk. */
const INSTALLER_MEMORY_MIB = 2048;

/**
 * A new machine with the product's current defaults. The default CPU model is provisional: the requirements leave it
 * to be decided by measurement.
 */
export function newVmConfig(id: string, name: string, kind: MachineKind): VmConfig {
  return {
    version: VM_CONFIG_VERSION,
    id,
    name,
    machine: kind.kind,
    osType: "linux",
    // (a light kind does not read it: the usual value, which a PC kind starts with)
    firmware: kind.firmware.includes("uefi") || kind.firmware.length === 0 ? "uefi" : kind.firmware[0],
    cpu: { model: kind.cpuModel, features: [], count: 2 },
    memoryMib: 2048,
    disks: [],
    cdroms: [null],
    nics: [],
    // (a light kind's is the terminal)
    display: kind.light ? "terminal" : "screen",
    screenDevice: kind.screens[0] ?? "virtio",
    kernelBoot: null,
    cloudInit: null,
    fwCfg: [],
    smbiosStrings: [],
    bootOrder: [...DEFAULT_BOOT_ORDER],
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
  /** What the machine's kind offers (its firmware, screens, CPU models), when it is known. */
  kind?: MachineKind;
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
  const kind = context.kind;
  if (kind !== undefined) {
    if (!kind.light && config.kernelBoot === null && !kind.firmware.includes(config.firmware)) {
      errors.push(
        `The ${kind.name} machine starts through ${kind.firmware.map(firmwareName).join(" or ")}, or boots a kernel directly.`,
      );
    }
    if (config.display === "screen" && !kind.screens.includes(config.screenDevice)) {
      errors.push(
        `The ${kind.name} machine has no ${screenName(config.screenDevice)}: choose another screen or the text terminal.`,
      );
    }
    if (config.smbiosStrings.length > 0 && !kind.smbios) {
      warnings.push(`The ${kind.name} machine has no SMBIOS: its OEM strings are not given to the guest.`);
    }
  }
  if (config.disks.length === 0 && !hasIso && config.kernelBoot === null) {
    errors.push("The machine has nothing to boot: attach a disk or an ISO, or boot a kernel directly.");
  }
  if (config.kernelBoot !== null && config.kernelBoot.kernel === "") errors.push("Choose the kernel to boot.");
  // (the fields are checked only when they make the user-data: the user's own user-data is not looked into)
  // (the fields are looked at only when they make the user-data; what they make is the guest's to judge, as with
  // Proxmox: these are warnings)
  if (config.cloudInit !== null && config.cloudInit.custom.userData === null) {
    const { user, passwordHash, sshKeys } = config.cloudInit;
    if (user !== "" && !USER_PATTERN.test(user)) {
      warnings.push(
        "Most Linux systems take user names of lowercase letters, digits, - and _, starting with a letter.",
      );
    }
    if (passwordHash === null && sshKeys.length === 0) {
      warnings.push("The user has no password and no SSH key: logging in needs what the image itself allows.");
    }
  }
  const fwCfgNames = new Set<string>();
  for (const item of config.fwCfg) {
    const bytes = new TextEncoder().encode(item.name).length;
    if (item.name === "") errors.push("A fw_cfg item needs a name.");
    else if (bytes > FW_CFG_NAME_BYTES)
      errors.push(`The fw_cfg name "${item.name}" is longer than ${FW_CFG_NAME_BYTES} bytes.`);
    else if (fwCfgNames.has(item.name)) errors.push(`Two fw_cfg items are named "${item.name}".`);
    else if (!item.name.startsWith("opt/")) {
      warnings.push(`The fw_cfg name "${item.name}" does not start with opt/ (the names QEMU keeps for users).`);
    }
    fwCfgNames.add(item.name);
  }
  if (config.smbiosStrings.some((text) => text === "")) errors.push("An SMBIOS string cannot be empty.");
  if (config.smbiosStrings.length > 255) errors.push("SMBIOS holds at most 255 OEM strings.");
  if (hasIso && memory < INSTALLER_MEMORY_MIB) {
    warnings.push(`Installers often need ${INSTALLER_MEMORY_MIB} MiB of memory or more to start.`);
  }

  if (config.nics.length > LIMITS.maxNics) errors.push(`A machine has at most ${LIMITS.maxNics} network cards.`);
  if (config.disks.length > LIMITS.maxDisks) errors.push(`A machine has at most ${LIMITS.maxDisks} disks.`);
  if (config.cdroms.length > LIMITS.maxCdroms) errors.push(`A machine has at most ${LIMITS.maxCdroms} CD/DVD drives.`);
  if (new Set(config.bootOrder).size !== config.bootOrder.length) errors.push("The boot order names a device twice.");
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

/** The shape saved by version 10, whose machine kind was called `arch`. */
type VmConfigV10 = Omit<VmConfig, "version" | "machine"> & { version: 10; arch: string };

/** The shape saved by version 9, before the machine kind (every machine was of the first kind, the PC). */
type VmConfigV9 = Omit<VmConfig, "version" | "machine"> & { version: 9 };

/** The shape saved by version 8, before the display device (it had the standard VGA). */
type VmConfigV8 = Omit<VmConfigV9, "version" | "screenDevice"> & { version: 8 };

/** The shape saved by version 7, before the boot order. */
type VmConfigV7 = Omit<VmConfigV8, "version" | "bootOrder"> & { version: 7 };

/** The shape saved by version 6, before fw_cfg items and SMBIOS strings. */
type VmConfigV6 = Omit<VmConfigV7, "version" | "fwCfg" | "smbiosStrings"> & { version: 6 };

/** The shape saved by version 5, whose cloud-init had no files of the user's own. */
type VmConfigV5 = Omit<VmConfigV6, "version" | "cloudInit"> & {
  version: 5;
  cloudInit: Omit<CloudInit, "custom"> | null;
};

/** The shape saved by version 4, before cloud-init. */
type VmConfigV4 = Omit<VmConfigV6, "version" | "cloudInit"> & { version: 4 };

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
  saved:
    | VmConfig
    | VmConfigV10
    | VmConfigV9
    | VmConfigV8
    | VmConfigV7
    | VmConfigV6
    | VmConfigV5
    | VmConfigV4
    | VmConfigV3
    | VmConfigV2
    | VmConfigV1,
  defaultNetwork: string,
  takenMacs: string[],
): VmConfig {
  if (saved.version === VM_CONFIG_VERSION) return saved;
  if (saved.version === 10) {
    const { arch, ...rest } = saved;
    return { ...rest, version: VM_CONFIG_VERSION, machine: arch };
  }
  if (saved.version === 9) return { ...saved, version: VM_CONFIG_VERSION, machine: "" };
  if (saved.version === 8) return { ...saved, version: VM_CONFIG_VERSION, machine: "", screenDevice: "vga" };
  const v7: VmConfigV7 =
    saved.version === 7
      ? saved
      : { ...toV6(saved, defaultNetwork, takenMacs), version: 7, fwCfg: [], smbiosStrings: [] };
  return {
    ...v7,
    version: VM_CONFIG_VERSION,
    machine: "",
    bootOrder: [...DEFAULT_BOOT_ORDER],
    screenDevice: "vga",
  };
}

function toV6(
  saved: VmConfigV6 | VmConfigV5 | VmConfigV4 | VmConfigV3 | VmConfigV2 | VmConfigV1,
  defaultNetwork: string,
  takenMacs: string[],
): VmConfigV6 {
  if (saved.version === 6) return saved;
  if (saved.version === 5) {
    const ci = saved.cloudInit;
    return { ...saved, version: 6, cloudInit: ci === null ? null : { ...ci, custom: { ...NO_CUSTOM_FILES } } };
  }
  return { ...toV4(saved, defaultNetwork, takenMacs), version: 6, cloudInit: null };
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
 * The files of the cloud-init seed disk ("NoCloud"). The user's own files go as they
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
/**
 * The meta-data and user-data the fields make, as Proxmox VE makes them (qemu-server's `Cloudinit.pm`,
 * `cloudinit_userdata`): the host name, the image's default user renamed to the user given (it keeps the image's
 * sudo, groups and shell), its password (the hash) and SSH keys, the password not expiring. Unlike Proxmox, no
 * `package_upgrade` (cloud-init's default is not to upgrade; the machines cannot reach the internet yet), and the
 * machine's id as the instance id.
 */
export function madeCloudInitFiles(
  config: Pick<VmConfig, "id" | "name">,
  ci: CloudInit,
): { metaData: string; userData: string } {
  const quote = (text: string) => JSON.stringify(text);
  const hostname =
    config.name
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "machine";
  const meta = `instance-id: ${quote(config.id)}\n`;
  const lines = ["#cloud-config", `hostname: ${hostname}`, "manage_etc_hosts: true", `fqdn: ${hostname}`];
  if (ci.user !== "") lines.push(`user: ${quote(ci.user)}`);
  if (ci.user === "root") lines.push("disable_root: False");
  if (ci.passwordHash !== null) lines.push(`password: ${quote(ci.passwordHash)}`);
  if (ci.sshKeys.length > 0) {
    lines.push("ssh_authorized_keys:");
    for (const key of ci.sshKeys) lines.push(`  - ${quote(key)}`);
  }
  lines.push("chpasswd:", "  expire: False");
  if (ci.user !== "root") lines.push("users:", "  - default");
  lines.push("");
  return { metaData: meta, userData: lines.join("\n") };
}

/** A firmware's name for people. */
function firmwareName(f: Firmware): string {
  return f === "uefi" ? "UEFI" : "BIOS";
}

/** A screen's name for people. */
function screenName(d: ScreenDevice): string {
  return d === "vga" ? "standard VGA" : d === "virtio" ? "VirtIO-GPU" : "VirGL";
}
