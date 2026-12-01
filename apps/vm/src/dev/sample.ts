// Sample data for looking at the screens during development: networks, ISO images, disks and machines. Only the
// development server offers it (#/dev/sample); the production build leaves it out.
//
// The ISO images are small placeholder files with real-looking names; nothing boots from them. Disks are new and
// empty, as a machine's disk is before it first starts. Running the samples again adds only what is missing.

import { type DisplayMode, type Firmware, newMac, newVmConfig, type OsType, type VmConfig } from "../store/config.ts";
import { createDisk } from "../store/images.ts";
import { type NetworkConfig, newNetworkConfig } from "../store/network.ts";
import { type VmStore } from "../store/store.ts";
import { machineKinds } from "../wasm.ts";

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
  /** the CPU model by its place among the kind's (later: newer), the first so many of its features, the count */
  cpu: { model: number; features: number; count: number };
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
    cpu: { model: 2, features: 0, count: 4 },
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
    cpu: { model: 2, features: 2, count: 8 },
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
    cpu: { model: 1, features: 0, count: 1 },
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
    cpu: { model: 1, features: 0, count: 2 },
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
    cpu: { model: 3, features: 1, count: 4 },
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
    cpu: { model: 0, features: 0, count: 1 },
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
      sample.diskGib === null ? [] : [(await createDisk(store, `${sample.name} disk`, sample.diskGib * GIB)).id];
    const nics = sample.networks.map((network) => {
      const mac = newMac(macs);
      macs.push(mac);
      return { network: networks.get(network)!.id, mac };
    });
    // (the samples are machines of the first kind)
    const kind = machineKinds()[0];
    const config: VmConfig = {
      ...newVmConfig(crypto.randomUUID(), sample.name, kind),
      osType: sample.osType,
      firmware: kind.firmware.includes(sample.firmware) ? sample.firmware : kind.firmware[0],
      cpu: {
        model: kind.cpuModels[Math.min(sample.cpu.model, kind.cpuModels.length - 1)],
        features: kind.cpuFeatures.slice(0, sample.cpu.features),
        count: sample.cpu.count,
      },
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
