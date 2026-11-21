// Sample data for looking at the screens during development: networks, ISO images, disks and machines. Only the
// development server offers it (#/dev/sample); the production build leaves it out.
//
// The ISO images are small placeholder files with real-looking names; nothing boots from them. Disks are new and
// empty, as a machine's disk is before it first starts. Running the samples again adds only what is missing.

import {
  type CpuFeature,
  type CpuModel,
  type DisplayMode,
  type Firmware,
  type NetworkConfig,
  type OsType,
  type VmConfig,
  type VmStore,
  newMac,
  newNetworkConfig,
  newVmConfig,
  createDisk,
} from "@tidemarksh/runtime";
import { WASM_URL } from "../wasm.ts";

const GIB = 2 ** 30;

interface SampleNetwork {
  name: string;
  subnet: string;
  services: boolean;
  notes: string;
}

const NETWORKS: SampleNetwork[] = [
  { name: "Lab", subnet: "10.0.2.0/24", services: true, notes: "Build and test machines." },
  {
    name: "Isolated",
    subnet: "192.168.50.0/24",
    services: false,
    notes: "No DHCP: alpine-router hands out addresses here.",
  },
];

const ISOS = [
  "debian-13.2.0-amd64-netinst.iso",
  "ubuntu-24.04.3-live-server-amd64.iso",
  "alpine-virt-3.22.2-x86_64.iso",
  "Fedora-Server-netinst-x86_64-43.iso",
  "archlinux-2026.11.01-x86_64.iso",
];

interface SampleVm {
  name: string;
  osType: OsType;
  firmware: Firmware;
  cpu: { model: CpuModel; features: CpuFeature[]; count: number };
  memoryMib: number;
  diskGib: number | null;
  iso: string | null;
  /** Names of the networks its cards plug into, in order. */
  networks: string[];
  display: DisplayMode;
  notes: string;
  started: boolean;
}

const VMS: SampleVm[] = [
  {
    name: "debian-dev",
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v3", features: [], count: 4 },
    memoryMib: 8192,
    diskGib: 64,
    iso: "debian-13.2.0-amd64-netinst.iso",
    networks: ["Default"],
    display: "screen",
    notes: "Rust and Go development.",
    started: true,
  },
  {
    name: "ubuntu-build",
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v3", features: ["aes", "pclmulqdq"], count: 8 },
    memoryMib: 16384,
    diskGib: 128,
    iso: null,
    networks: ["Default", "Lab"],
    display: "terminal",
    notes: "CI runner for the Lab network.",
    started: true,
  },
  {
    name: "alpine-router",
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v2", features: [], count: 1 },
    memoryMib: 512,
    diskGib: 1,
    iso: "alpine-virt-3.22.2-x86_64.iso",
    networks: ["Default", "Lab", "Isolated"],
    display: "terminal",
    notes: "Routes between Lab and Isolated, and serves DHCP on Isolated.",
    started: true,
  },
  {
    name: "fedora-test",
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v2", features: [], count: 2 },
    memoryMib: 4096,
    diskGib: 40,
    iso: "Fedora-Server-netinst-x86_64-43.iso",
    networks: ["Lab"],
    display: "screen",
    notes: "",
    started: false,
  },
  {
    name: "arch-scratch",
    osType: "linux",
    firmware: "uefi",
    cpu: { model: "x86-64-v4", features: ["sha"], count: 4 },
    memoryMib: 4096,
    diskGib: null,
    iso: "archlinux-2026.11.01-x86_64.iso",
    networks: [],
    display: "screen",
    notes: "Live system only, no disk.",
    started: false,
  },
  {
    name: "legacy-bios",
    osType: "other",
    firmware: "bios",
    cpu: { model: "x86-64-v1", features: [], count: 1 },
    memoryMib: 1024,
    diskGib: 8,
    iso: null,
    networks: ["Isolated"],
    display: "screen",
    notes: "An old disk image that boots only with BIOS.",
    started: false,
  },
];

/** Adds the sample data that is not there yet. `progress` hears a line per step. */
export async function addSampleData(store: VmStore, progress: (line: string) => void): Promise<void> {
  // Networks
  const networks = new Map<string, NetworkConfig>();
  for (const network of await store.listNetworks()) networks.set(network.config.name, network.config);
  for (const sample of NETWORKS) {
    if (networks.has(sample.name)) continue;
    const config = {
      ...newNetworkConfig(crypto.randomUUID(), sample.name, []),
      subnet: sample.subnet,
      services: sample.services,
      notes: sample.notes,
    };
    await store.createNetwork(config);
    networks.set(sample.name, config);
    progress(`Network ${sample.name}`);
  }

  // ISO images
  const isos = new Map<string, string>();
  for (const image of await store.listImages()) if (image.kind === "iso") isos.set(image.name, image.id);
  for (const name of ISOS) {
    if (isos.has(name)) continue;
    const placeholder = new File([`Sample placeholder for ${name}. Nothing boots from it.\n`], name);
    isos.set(name, (await store.importImage("iso", { file: placeholder })).id);
    progress(`ISO ${name}`);
  }

  // Machines, each with its own new disk
  const existing = await store.listVms();
  const names = new Set(existing.map((vm) => vm.config.name));
  const macs = existing.flatMap((vm) => vm.config.nics.map((nic) => nic.mac));
  for (const sample of VMS) {
    if (names.has(sample.name)) continue;
    const disks =
      sample.diskGib === null
        ? []
        : [(await createDisk(store, WASM_URL, `${sample.name} disk`, sample.diskGib * GIB)).id];
    const nics = sample.networks.map((network) => {
      const mac = newMac(macs);
      macs.push(mac);
      return { network: networks.get(network)!.id, mac };
    });
    const config: VmConfig = {
      ...newVmConfig(crypto.randomUUID(), sample.name),
      osType: sample.osType,
      firmware: sample.firmware,
      cpu: sample.cpu,
      memoryMib: sample.memoryMib,
      disks,
      cdroms: [sample.iso === null ? null : isos.get(sample.iso)!],
      nics,
      display: sample.display,
      notes: sample.notes,
    };
    await store.createVm(config);
    if (sample.started) await store.markStarted(config.id);
    progress(`Machine ${sample.name}`);
  }
}
