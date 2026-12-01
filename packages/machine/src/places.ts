// What a machine runs on besides its configuration and its modules: where its files are (its drives' images, its
// firmware's variables, its saved state), the networks its cards are plugged into, and what keeps what the machine
// hands back (the networks' leases, that it was saved, that it went on from what was saved). The machines of both
// products (`@tidemarksh/system`, `@tidemarksh/user`) take this; what answers it is the caller's: the browser's storage
// of machines (`storePlaces`), or the SDK's places for a machine made from its options.

import { type FileAt, opfs } from "./file.ts";
import type { NetworkStart } from "@tidemarksh/net";
import { parseSubnet } from "./network.ts";
import type { VmConfig } from "./config.ts";
import { SUSPEND_FILES, type VmStore } from "./store.ts";

/** A drive's image: its file and its size. */
export interface ImagePlace {
  file: FileAt;
  bytes: number;
}

/** An image a disk is over, named as the disks name it; a copy of the file at `remote.url`, filled as it is read. */
export interface ImageBelow extends ImagePlace {
  name: string;
  remote?: { url: string; size: number; fetched: FileAt };
}

export interface Drives {
  disks: ImagePlace[];
  /** the images the disks are over, and theirs */
  below: ImageBelow[];
  /** the CD/DVD drives: an image, or none in the drive */
  cds: (ImagePlace | null)[];
}

export interface MachinePlaces {
  /** the images of the machine's drives */
  drives(): Promise<Drives>;
  /** a kernel booted directly and its initial RAM disk (the configuration's `kernelBoot`) */
  bootFiles(): Promise<{ kernel: Uint8Array; initrd: Uint8Array | null }>;
  /** the place of the firmware's variable store, and what is in it: made from `empty` the first time */
  variables(empty: Uint8Array): Promise<{ at: FileAt; bytes: Uint8Array }>;
  /** where Suspend writes the machine's memory and its devices' state (none: the machine cannot be saved) */
  readonly saveAt: { memory: FileAt; state: FileAt } | null;
  /** the machine's saved state and where its memory is, if it is to go on from them */
  savedState(): Promise<{ state: Uint8Array; memory: FileAt } | null>;
  /** the machine was saved and stopped */
  saved(): Promise<void>;
  /** the machine went on from its saved state: it is not to be used again */
  resumed(): Promise<void>;
  /** the networks of these ids, with their leases */
  networks(ids: string[]): Promise<NetworkStart[]>;
  /** a network's leases changed */
  keepLeases(network: string, leases: Uint8Array): void;
}

/** The places of a machine kept in the browser's storage (`VmStore`): its images, variables and saved state there. */
export function storePlaces(store: VmStore, config: VmConfig): MachinePlaces {
  const at = (path: string[]) => opfs(path.join("/"));
  const id = config.id;
  const imageBytes = async (imageId: string, what: string) => {
    const blob = await store.readImage(imageId);
    if (blob === undefined) throw new Error(`the ${what} (${imageId}) is no longer in the storage`);
    return new Uint8Array(await blob.arrayBuffer());
  };
  return {
    async drives() {
      const images = await store.listImages();
      const disks = config.disks.map((diskId) => {
        const disk = images.find((image) => image.id === diskId);
        if (disk === undefined) throw new Error(`the disk (${diskId}) is no longer in the storage`);
        return { file: at(store.imageDataPath(disk.id)), bytes: disk.sizeBytes };
      });
      const cds = config.cdroms.map((isoId) => {
        if (isoId === null) return null;
        const iso = images.find((image) => image.id === isoId);
        if (iso === undefined) throw new Error(`the ISO image (${isoId}) is no longer in the storage`);
        return { file: at(store.imageDataPath(iso.id)), bytes: iso.sizeBytes };
      });
      // the images the disks are over, and theirs (by their ids, which the disks name them by)
      const below: ImageBelow[] = [];
      const under = (imageId: string | undefined) => {
        const image = images.find((i) => i.id === imageId);
        if (image === undefined || below.some((b) => b.name === image.id)) return;
        below.push({
          name: image.id,
          file: at(store.imageDataPath(image.id)),
          bytes: image.sizeBytes,
          ...(image.remote ? { remote: { ...image.remote, fetched: at(store.imageFetchedPath(image.id)) } } : {}),
        });
        under(image.below);
      };
      for (const diskId of config.disks) under(images.find((i) => i.id === diskId)?.below);
      return { disks, below, cds };
    },
    async bootFiles() {
      const boot = config.kernelBoot;
      if (boot === null) throw new Error("the machine boots no kernel directly");
      return {
        kernel: await imageBytes(boot.kernel, "kernel"),
        initrd: boot.initrd ? await imageBytes(boot.initrd, "initial RAM disk") : null,
      };
    },
    async variables(empty) {
      const saved = await store.readVmFile(id, UEFI_VARS);
      if (saved === undefined) {
        await store.writeVmFile(id, UEFI_VARS, empty);
        return { at: at(store.vmFilePath(id, UEFI_VARS)), bytes: empty };
      }
      // (the firmware finds its store at a place that follows from its size: a store of another size is not used)
      if (saved.size !== empty.length) {
        throw new Error(
          `the machine's UEFI variables (${saved.size} bytes) do not fit this firmware's store (${empty.length} bytes)`,
        );
      }
      return { at: at(store.vmFilePath(id, UEFI_VARS)), bytes: new Uint8Array(await saved.arrayBuffer()) };
    },
    saveAt: {
      memory: at(store.vmFilePath(id, SUSPEND_FILES.memory)),
      state: at(store.vmFilePath(id, SUSPEND_FILES.state)),
    },
    async savedState() {
      if (!(await store.getVm(id))?.record.suspendedAt) return null;
      const state = await store.readVmFile(id, SUSPEND_FILES.state);
      if (state === undefined) throw new Error("the machine's saved state is no longer in the storage");
      return {
        state: new Uint8Array(await state.arrayBuffer()),
        memory: at(store.vmFilePath(id, SUSPEND_FILES.memory)),
      };
    },
    saved: () => store.markSuspended(id),
    resumed: () => store.discardSuspended(id),
    async networks(ids) {
      const configs = (await store.listNetworks()).map((summary) => summary.config);
      return Promise.all(
        ids.map(async (networkId) => {
          const network = configs.find((n) => n.id === networkId);
          if (network === undefined) throw new Error("a network card is plugged into a network that no longer exists");
          const subnet = parseSubnet(network.subnet);
          if (subnet === undefined) throw new Error(`the network "${network.name}" has no valid subnet`);
          return {
            id: networkId,
            base: subnet.base,
            prefix: subnet.prefix,
            services: network.services,
            internet: network.internet,
            leases: await store.readNetworkLeases(networkId),
          };
        }),
      );
    },
    keepLeases: (network, leases) => void store.writeNetworkLeases(network, leases),
  };
}

/** The name of a machine's UEFI variable store among its files (as machines have kept it). */
const UEFI_VARS = "uefi-vars";
