// The disks' thread: it serves the disks' requests and the CD/DVD drives' reads against their images (the devices' module's `tm_u_run_disk`, for
// as long as the machine runs), as the system product's files thread does. An image is a file at its place
// (`@tidemarksh/machine`'s `openFile`: OPFS in a browser, the file system in Node.js).
import { EngineThread } from "@tidemarksh/engine";
import { type SyncAccessHandle, openFile, remoteHandle } from "@tidemarksh/machine";
import { type SyncFile, devicesInstance } from "./devices.ts";
import type { DiskImage, DiskStart } from "./shared.ts";
import { parentPort } from "./port.ts";

const port = await parentPort();
const log = (text: string) => port.post({ kind: "log", text });
port.listen((m) => {
  if ((m as DiskStart).kind === "start") void serve(m as DiskStart);
});

async function serve(s: DiskStart) {
  const files: SyncFile[] = [];
  // (the disks' images, then the CD/DVD drives', then the images the disks are over: storage 0, 1, ... in the
  // devices' module)
  for (const d of s.disks) files.push(await open(d, false));
  for (const d of [...s.cds, ...s.below]) files.push(await open(d, true));
  const engine = new EngineThread(s.engine.module, s.engineMemory, s.guest, s.engine.shared, s.engineRoom, [], log);
  const devices = devicesInstance(s.devices, s.guest, engine.exports, s.devicesRoom, files, log);
  if (devices.exports.tm_u_run_disk() !== 0) log("the disks' thread stopped: an image could not be used");
}

/** An image's file (`readOnly`: a CD/DVD's, or an image a disk is over, which other machines may read too). */
async function open(d: DiskImage, readOnly: boolean): Promise<SyncFile> {
  // (a copy of a file at a URL, filled as it is read: this thread writes the copy)
  const r = d.remote;
  if (r !== undefined) {
    return asSyncFile(remoteHandle(await openFile(d.file), await openFile(r.fetched, { create: true }), r.url, r.size));
  }
  return asSyncFile(await openFile(d.file, { readOnly }));
}

/** The devices' view of an opened file (which reads into and writes from the guest's shared memory itself). */
function asSyncFile(h: SyncAccessHandle): SyncFile {
  return {
    size: () => h.getSize(),
    read: (offset, into) => h.read(into, { at: offset }) === into.length,
    write: (offset, from) => h.write(from, { at: offset }) === from.length,
    truncate: (size) => (h.truncate(size), true),
    flush: () => (h.flush(), true),
  };
}
