import { For, Loading, Show, createMemo, createSignal, useContext } from "solid-js";
import { type ImageKind, type ImageSummary } from "@tidemarksh/machine";
import { type RawTarget, exportDiskRaw, growDisk, importDisk } from "@tidemarksh/system";

import { AppContext } from "../app.tsx";
import { ImportImageDialog } from "../components/ImportImageDialog.tsx";
import { GIB, formatBytes, formatDate } from "../format.ts";
import { DeleteIcon, ExportIcon, GrowIcon, ImportFileIcon } from "../icons.ts";
import { wasmUrl } from "../wasm.ts";

/** Files dropped on the page become ISOs by their extension and disk images otherwise. */
function kindOf(file: File): ImageKind {
  return file.name.toLowerCase().endsWith(".iso") ? "iso" : "disk";
}

/** The browser's "save as" for a file written as it is made (Chrome and Edge have it; Firefox and Safari do not). */
type SavePicker = (options: { suggestedName: string }) => Promise<{
  createWritable(): Promise<{
    write(chunk: { type: "write"; position: number; data: ArrayBuffer }): Promise<void>;
    truncate(size: number): Promise<void>;
    close(): Promise<void>;
  }>;
}>;
const savePicker = (globalThis as { showSaveFilePicker?: SavePicker }).showSaveFilePicker;

/** A disk's name without the extension of the file it came from. */
function baseName(name: string): string {
  return name.replace(/\.(raw|img|qcow2)$/i, "");
}

export function StoragePage() {
  const app = useContext(AppContext);
  const isos = createMemo(() => app.images().filter((image) => image.kind === "iso"));
  const disks = createMemo(() => app.images().filter((image) => image.kind === "disk"));
  const bootFiles = createMemo(() => app.images().filter((image) => image.kind === "boot"));
  const cloudImages = createMemo(() => app.images().filter((image) => image.kind === "cloud"));
  const [importing, setImporting] = createSignal<"iso" | "cloud">();
  const [dragging, setDragging] = createSignal(false);

  const machineNames = (image: ImageSummary) =>
    image.usedBy
      .map((id) => app.vms().find((vm) => vm.config.id === id)?.config.name ?? id)
      .sort((a, b) => a.localeCompare(b))
      .join(", ") || "-";

  const importFile = async (kind: ImageKind, file: File) => {
    await app
      .runTask(`Import ${file.name}`, (progress) => {
        const report = (bytes: number, total: number | undefined) =>
          progress(total ? bytes / total : undefined, `${formatBytes(bytes)} of ${formatBytes(total ?? file.size)}`);
        // (a disk is converted to the format machines use; ISOs and boot files are kept as they are)
        return kind === "disk"
          ? importDisk(app.store, wasmUrl(), file, report)
          : app.store.importImage(kind, { file }, report);
      })
      .catch(() => {});
    app.reload();
  };

  /** A disk a running machine uses is not exported: the copy could be half old, half new. */
  // (a suspended machine's disks are in use too: its saved state expects them as they are)
  const inUse = (image: ImageSummary) =>
    image.usedBy.some((id) => app.stateOf(app.vms().find((vm) => vm.config.id === id)) !== "stopped");

  const remove = async (image: ImageSummary) => {
    if (!window.confirm(`Delete "${image.name}"?`)) return;
    await app.runTask(`Delete ${image.name}`, () => app.store.deleteImage(image.id)).catch(() => {});
    app.reload();
  };

  const download = async (image: ImageSummary) => {
    const blob = await app.store.readImage(image.id);
    if (blob === undefined) return;
    const link = document.createElement("a");
    link.href = URL.createObjectURL(blob);
    link.download = image.kind === "disk" ? `${baseName(image.name)}.qcow2` : image.name;
    link.click();
    URL.revokeObjectURL(link.href);
  };

  const exportRaw = async (image: ImageSummary) => {
    if (savePicker === undefined) return;
    let file: Awaited<ReturnType<Awaited<ReturnType<SavePicker>>["createWritable"]>>;
    try {
      file = await (await savePicker({ suggestedName: `${baseName(image.name)}.raw` })).createWritable();
    } catch {
      return; // the user closed the picker
    }
    const target: RawTarget = {
      write: (data, position) => file.write({ type: "write", position, data }),
      finish: async (size) => {
        await file.truncate(size);
        await file.close();
      },
    };
    await app
      .runTask(`Export ${image.name}`, (progress) =>
        exportDiskRaw(app.store, wasmUrl(), image.id, target, (bytes, total) =>
          progress(bytes / total, `${formatBytes(bytes)} of ${formatBytes(total)}`),
        ),
      )
      .catch(() => {});
  };

  /** A disk is made larger, never smaller; the guest grows its partition itself. */
  const grow = async (image: ImageSummary) => {
    const now = image.sizeBytes / GIB;
    const answer = window.prompt(
      `Grow "${image.name}" to how many GiB? It has ${now.toFixed(1)} GiB.`,
      `${Math.ceil(now * 2)}`,
    );
    if (answer === null) return;
    const gib = Number(answer);
    if (!Number.isFinite(gib) || gib * GIB <= image.sizeBytes) {
      window.alert("A disk can only grow: give a size larger than it has now.");
      return;
    }
    await app
      .runTask(`Grow ${image.name}`, () => growDisk(app.store, wasmUrl(), image.id, Math.round(gib * GIB)))
      .catch(() => {});
    app.reload();
  };

  const filePicker = (kind: ImageKind, label: string) => (
    <label class="button">
      <ImportFileIcon />
      {label}
      <input
        type="file"
        hidden
        accept={kind === "iso" ? ".iso" : undefined}
        onChange={(event) => {
          const file = event.currentTarget.files?.[0];
          event.currentTarget.value = "";
          if (file) void importFile(kind, file);
        }}
      />
    </label>
  );

  const table = (images: () => ImageSummary[], kind: ImageKind) => (
    <table class="grid">
      <thead>
        <tr>
          <th>Name</th>
          <th>{kind === "disk" ? "Capacity" : "Size"}</th>
          <th>Stored</th>
          <th>Used by</th>
          <th>Added</th>
          <th />
        </tr>
      </thead>
      <tbody>
        <For
          each={images()}
          keyed={(image) => image.id}
          fallback={
            <tr>
              <td colspan={6} class="empty">
                {kind === "iso"
                  ? "No ISOs yet."
                  : kind === "disk"
                    ? "No disks yet."
                    : kind === "cloud"
                      ? "No cloud images yet. One is kept here when a machine is made from it."
                      : "No boot files yet."}
              </td>
            </tr>
          }
        >
          {(image) => (
            <tr>
              <td>{image().name}</td>
              <td>{formatBytes(image().sizeBytes)}</td>
              <td>{formatBytes(image().usedBytes)}</td>
              <td>{machineNames(image())}</td>
              <td>{formatDate(image().createdAt)}</td>
              <td class="actions">
                <Show when={kind === "disk"}>
                  <button
                    type="button"
                    disabled={inUse(image())}
                    title={inUse(image()) ? "A running machine uses it" : "Download the disk as a qcow2 image"}
                    onClick={() => void download(image())}
                  >
                    <ExportIcon />
                    Export
                  </button>
                  <button
                    type="button"
                    disabled={inUse(image()) || savePicker === undefined}
                    title={
                      inUse(image())
                        ? "A running machine uses it"
                        : savePicker === undefined
                          ? "This browser cannot save a file as it is written: export the qcow2 image instead"
                          : "Save the disk as a raw image (where it is empty, the file takes no room on most file systems)"
                    }
                    onClick={() => void exportRaw(image())}
                  >
                    <ExportIcon />
                    Export raw
                  </button>
                  <button
                    type="button"
                    disabled={inUse(image())}
                    title={inUse(image()) ? "A running machine uses it" : "Make the disk larger"}
                    onClick={() => void grow(image())}
                  >
                    <GrowIcon />
                    Grow
                  </button>
                </Show>
                <button
                  type="button"
                  class="danger"
                  disabled={image().usedBy.length > 0}
                  title={image().usedBy.length > 0 ? "Attached to a machine" : undefined}
                  onClick={() => void remove(image())}
                >
                  <DeleteIcon />
                  Delete
                </button>
              </td>
            </tr>
          )}
        </For>
      </tbody>
    </table>
  );

  return (
    <section
      class={["page", { dragging: dragging() }]}
      onDragOver={(event) => {
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(event) => {
        event.preventDefault();
        setDragging(false);
        for (const file of event.dataTransfer?.files ?? []) void importFile(kindOf(file), file);
      }}
    >
      <div class="header-row">
        <h1>Storage</h1>
      </div>
      <p class="hint">
        To make a machine, use Create VM: it imports what it needs. Files dropped here are kept: .iso files as ISOs,
        anything else as a disk (raw or qcow2).
      </p>
      <Loading fallback={<p class="muted">Loading...</p>}>
        <div class="header-row">
          <h2>ISO images</h2>
          <div class="toolbar">
            <button type="button" onClick={() => setImporting("iso")}>
              <ImportFileIcon />
              Import ISO...
            </button>
          </div>
        </div>
        {table(isos, "iso")}
        <div class="header-row">
          <h2>Cloud images</h2>
          <div class="toolbar">
            <button type="button" onClick={() => setImporting("cloud")}>
              <ImportFileIcon />
              Import cloud image...
            </button>
          </div>
        </div>
        <p class="hint">Kept as they came; each machine made from one gets its own copy as its disk.</p>
        {table(cloudImages, "cloud")}
        <div class="header-row">
          <h2>Disks</h2>
          <div class="toolbar">{filePicker("disk", "Import disk image")}</div>
        </div>
        {table(disks, "disk")}
        <div class="header-row">
          <h2>Boot files</h2>
          <div class="toolbar">{filePicker("boot", "Import boot file")}</div>
        </div>
        <p class="hint">Kernels and initial RAM disks, for machines that boot a Linux kernel directly.</p>
        {table(bootFiles, "boot")}
      </Loading>
      <Show when={importing()}>
        {(kind) => <ImportImageDialog kind={kind()} onClose={() => setImporting(undefined)} />}
      </Show>
    </section>
  );
}
