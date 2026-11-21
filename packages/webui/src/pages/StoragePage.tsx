import { For, Loading, Show, createMemo, createSignal, useContext } from "solid-js";
import type { ImageKind, ImageSummary } from "@tidemarksh/runtime";

import { AppContext } from "../app.tsx";
import { formatBytes, formatDate } from "../format.ts";
import { DeleteIcon, ExportIcon, ImportFileIcon, ImportUrlIcon } from "../icons.ts";

/** Files dropped on the page become ISOs by their extension and disk images otherwise. */
function kindOf(file: File): ImageKind {
  return file.name.toLowerCase().endsWith(".iso") ? "iso" : "disk";
}

export function StoragePage() {
  const app = useContext(AppContext);
  const isos = createMemo(() => app.images().filter((image) => image.kind === "iso"));
  const disks = createMemo(() => app.images().filter((image) => image.kind === "disk"));
  const [url, setUrl] = createSignal("");
  const [dragging, setDragging] = createSignal(false);

  const machineNames = (image: ImageSummary) =>
    image.usedBy
      .map((id) => app.vms().find((vm) => vm.config.id === id)?.config.name ?? id)
      .sort((a, b) => a.localeCompare(b))
      .join(", ") || "-";

  const importFile = async (kind: ImageKind, file: File) => {
    await app
      .runTask(`Import ${file.name}`, (progress) =>
        app.store.importImage(kind, { file }, (bytes, total) =>
          progress(total ? bytes / total : undefined, formatBytes(bytes)),
        ),
      )
      .catch(() => {});
    app.reload();
  };

  const importUrl = async () => {
    const address = url().trim();
    if (address === "") return;
    setUrl("");
    await app
      .runTask(`Import ${address}`, (progress) =>
        app.store.importImage("iso", { url: address }, (bytes, total) =>
          progress(total ? bytes / total : undefined, formatBytes(bytes)),
        ),
      )
      .catch(() => {});
    app.reload();
  };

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
    link.download = image.kind === "disk" ? `${image.name}.raw` : image.name;
    link.click();
    URL.revokeObjectURL(link.href);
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
                {kind === "iso" ? "No ISOs yet." : "No disks yet."}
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
                  <button type="button" onClick={() => void download(image())} title="Export as a raw image">
                    <ExportIcon />
                    Export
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
      <p class="hint">Drop files here: .iso files become ISOs, anything else a raw disk image.</p>
      <Loading fallback={<p class="muted">Loading...</p>}>
        <div class="header-row">
          <h2>ISO images</h2>
          <div class="toolbar">
            <input
              type="url"
              class="url"
              placeholder="https://..."
              title="Until the relay exists, the server must allow this page to read the file (CORS)."
              value={url()}
              onInput={(event) => setUrl(event.currentTarget.value)}
            />
            <button type="button" disabled={url().trim() === ""} onClick={() => void importUrl()}>
              <ImportUrlIcon />
              Import from URL
            </button>
            <span class="separator" />
            {filePicker("iso", "Import ISO file")}
          </div>
        </div>
        {table(isos, "iso")}
        <div class="header-row">
          <h2>Disks</h2>
          <div class="toolbar">{filePicker("disk", "Import raw disk image")}</div>
        </div>
        {table(disks, "disk")}
      </Loading>
    </section>
  );
}
