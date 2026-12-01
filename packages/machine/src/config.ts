// The configuration of a machine, as the user chose it.
//
// Only the user's choices are saved. Defaults are applied when a machine starts, so that a product update can change
// a default without rewriting saved machines. The authoritative shape will be defined by the Rust side
// (crates/system/machine), which builds a machine from it; this TypeScript shape is the first version of it.

/** Version of the saved shape. Bump it when the shape changes, and migrate old saves when reading them. */
export const VM_CONFIG_VERSION = 11;

import type { MachineKind } from "./machines.ts";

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
