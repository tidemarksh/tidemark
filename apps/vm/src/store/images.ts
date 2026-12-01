// The images of the browser's storage as the user makes and moves them: a new disk, a disk imported from a raw or
// qcow2 file, a disk over a kept cloud image, a disk grown, a disk exported as a raw file, an image downloaded through
// the relay. The work is the SDK's disk tools on the images' files; the storage keeps their ids, names and sizes.

import { type FileAt, type RawTarget, type Relay, fetchThroughRelay, opfs } from "@tidemarksh/sdk";

import { assetsBase, tools } from "../wasm.ts";
import { fileNameOf } from "./file-name.ts";
import type { ImageMeta, ImageSource, PlainImageKind, VmStore } from "./store.ts";

export type { RawTarget };

/** An image's file in the storage. */
export function placeOf(store: VmStore, id: string): FileAt {
  return opfs(store.imageDataPath(id).join("/"));
}

/** A new, empty disk of `sizeBytes` capacity. It takes room only as the guest writes to it. */
export function createDisk(store: VmStore, name: string, sizeBytes: number): Promise<ImageMeta> {
  return store.addImage("disk", name, { type: "new" }, async ({ path }) => {
    await (await tools()).makeDisk(opfs(path.join("/")), sizeBytes);
    return sizeBytes;
  });
}

/**
 * A disk from a raw or qcow2 image the user picked, written anew in the format kept here: what is all zeros takes no
 * room, compressed clusters are expanded. With `growTo`, a disk smaller than that is then grown to it (a cloud image,
 * to the machine's disk size). `onProgress` hears how far it is, of a total.
 */
export function importDisk(
  store: VmStore,
  file: File,
  onProgress?: (done: number, total: number) => void,
  options: { name?: string; growTo?: number; source?: ImageSource } = {},
): Promise<ImageMeta> {
  const name = options.name ?? file.name;
  return store.addImage("disk", name, options.source ?? { type: "file", fileName: file.name }, async ({ path }) =>
    (await tools()).importImage(file, opfs(path.join("/")), { growTo: options.growTo, onProgress }),
  );
}

/** The size of the disk a qcow2 image holds (its header says), or undefined: not a qcow2 image. */
async function qcow2Size(data: Blob): Promise<number | undefined> {
  const head = new DataView(await data.slice(0, 32).arrayBuffer());
  if (head.byteLength < 32 || head.getUint32(0) !== 0x514649fb) return undefined;
  return Number(head.getBigUint64(24));
}

/** A disk others are over: its image's id, and its size as a disk. */
export interface Base {
  id: string;
  sizeBytes: number;
}

/**
 * What machines' disks made from a kept cloud image (`kind` "cloud") are over (`diskFromImage`): a qcow2 image as it
 * came (compressed or not: it is read, never written); another (raw) written anew as a disk, once, and kept.
 */
export async function baseOfImage(
  store: VmStore,
  imageId: string,
  onProgress?: (done: number, total: number) => void,
): Promise<Base> {
  const images = await store.listImages();
  const image = images.find((i) => i.id === imageId);
  const data = await store.readImage(imageId);
  if (image === undefined || data === undefined) throw new Error("The cloud image is no longer in the storage.");
  const size = await qcow2Size(data);
  if (size !== undefined) return { id: imageId, sizeBytes: size };
  const made = images.find((i) => i.source.type === "image" && i.source.id === imageId);
  if (made !== undefined) return made;
  const file = data instanceof File ? data : new File([data], image.name);
  return importDisk(store, file, onProgress, {
    name: `${image.name} as a disk`,
    source: { type: "image", id: imageId },
  });
}

/** A new disk over `below` (a qcow2 backing file): it reads as that one, holds only what is written to it, and
 *  `below` is not written. It takes no time and little room. */
export function diskOver(store: VmStore, below: Base, name: string): Promise<ImageMeta> {
  return store.addImage(
    "disk",
    name,
    { type: "new" },
    async ({ path }) => {
      await (await tools()).makeDiskOver(opfs(path.join("/")), below.sizeBytes, below.id);
      return below.sizeBytes;
    },
    below.id,
  );
}

/** Make a disk `sizeBytes` large (never smaller). It fails while a machine runs on the disk. */
export async function growDisk(store: VmStore, id: string, sizeBytes: number): Promise<void> {
  await (await tools()).growImage(placeOf(store, id), sizeBytes);
  await store.setImageSize(id, sizeBytes);
}

/**
 * A machine's disk made from a kept cloud image: a disk over the image's base (`baseOfImage`), grown to `growTo`. The
 * kept image and its base stay as they are, for the next machine.
 */
export async function diskFromImage(
  store: VmStore,
  imageId: string,
  name: string,
  growTo: number,
  onProgress?: (done: number, total: number) => void,
): Promise<ImageMeta> {
  const base = await baseOfImage(store, imageId, onProgress);
  const disk = await diskOver(store, base, name);
  if (growTo <= disk.sizeBytes) return disk;
  await growDisk(store, disk.id, growTo);
  return { ...disk, sizeBytes: growTo };
}

/** The images a disk is over, nearest first, as the disk names them (with what a copy of a URL's file needs). */
export async function imagesBelow(
  store: VmStore,
  id: string,
): Promise<{ name: string; file: FileAt; remote?: { url: string; size: number; fetched: FileAt } }[]> {
  const images = await store.listImages();
  const below: { name: string; file: FileAt; remote?: { url: string; size: number; fetched: FileAt } }[] = [];
  for (let at = images.find((i) => i.id === id)?.below; at !== undefined;) {
    const image = images.find((i) => i.id === at);
    below.push({
      name: at,
      file: placeOf(store, at),
      ...(image?.remote ? { remote: { ...image.remote, fetched: opfs(store.imageFetchedPath(at).join("/")) } } : {}),
    });
    at = image?.below;
  }
  return below;
}

/**
 * Write a disk as a raw image to `target`. It fails while a machine runs on the disk (the machine holds its file).
 * `onProgress` hears the bytes done so far, and the disk's size.
 */
export async function exportDiskRaw(
  store: VmStore,
  id: string,
  target: RawTarget,
  onProgress?: (bytes: number, total: number) => void,
): Promise<void> {
  const below = (await imagesBelow(store, id)).map((b) => ({ file: b.file, name: b.name }));
  return (await tools()).readImageRaw(placeOf(store, id), below, target, onProgress);
}

/** An ISO, a boot file or a cloud image downloaded through the relay into the store. */
export function downloadThroughRelay(
  store: VmStore,
  relay: Relay,
  kind: PlainImageKind,
  url: string,
  onProgress?: (bytes: number, total: number | undefined) => void,
  name?: string,
): Promise<ImageMeta> {
  return store.addImage(kind, name ?? fileNameOf(url), { type: "url", url }, ({ path }) =>
    fetchThroughRelay(relay, url, opfs(path.join("/")), { assets: assetsBase(), onProgress }),
  );
}
