// Storage's "Import..." for an ISO or a cloud image: the same picker as Create VM (this device or a URL, the URL checked
// as it is typed), for keeping one ahead of making a machine (not the main way in).

import { Show, createMemo, createStore, onSettled, useContext } from "solid-js";

import { downloadThroughRelay, readRelaySettings } from "@tidemarksh/machine";

import { AppContext } from "../app.tsx";
import { formatBytes } from "../format.ts";
import { CancelIcon, ImportFileIcon } from "../icons.ts";
import { DOWNLOAD_WASM_URL } from "../wasm.ts";
import { SourcePicker, chosenSource, newSourceState, resolveSource, sourceProblem } from "./SourcePicker.tsx";

const WHAT = { iso: "ISO", cloud: "cloud image" } as const;

/** Progress as the task bar shows it. */
const report =
  (progress: (fraction: number | undefined, text: string) => void) => (bytes: number, total: number | undefined) =>
    progress(total ? bytes / total : undefined, `${formatBytes(bytes)}${total ? ` of ${formatBytes(total)}` : ""}`);

export function ImportImageDialog(props: { kind: "iso" | "cloud"; onClose: () => void }) {
  const app = useContext(AppContext);
  const [state, setState] = createStore(newSourceState());
  let dialog: HTMLDialogElement | undefined;
  onSettled(() => {
    dialog?.showModal();
  });
  const resolved = createMemo(() => resolveSource(state, []));
  const problem = createMemo(() => sourceProblem(resolved(), WHAT[props.kind]));

  const run = async () => {
    const source = chosenSource(resolved());
    const check = resolved().check;
    const urlName = check?.ok ? check.name : undefined;
    // (a URL the page cannot read comes through the relay the check went through)
    const relay = check?.ok && check.via === "relay" ? readRelaySettings() : null;
    dialog?.close();
    if (source === null || source.type === "kept") return;
    const label = source.type === "file" ? source.file.name : (urlName ?? source.url);
    await app
      .runTask(`Import ${label}`, (progress) =>
        source.type === "url" && relay !== null
          ? downloadThroughRelay(app.store, DOWNLOAD_WASM_URL, relay, props.kind, source.url, report(progress), urlName)
          : app.store.importImage(
              props.kind,
              source.type === "file" ? { file: source.file } : { url: source.url, name: urlName },
              report(progress),
            ),
      )
      .catch(() => {});
    app.reload();
  };

  return (
    <dialog
      class="window form-dialog"
      ref={(element) => (dialog = element)}
      onClose={() => props.onClose()}
      onDragOver={(event) => event.preventDefault()}
      onDrop={(event) => {
        event.preventDefault();
        const file = event.dataTransfer?.files[0];
        if (file !== undefined) setState((s) => void Object.assign(s, { tab: "file", file }));
      }}
    >
      <header>
        <h2>Import {props.kind === "iso" ? "an ISO" : "a cloud image"}</h2>
      </header>
      <section class="dialog-body">
        <div class="field">
          <SourcePicker
            what={WHAT[props.kind]}
            accept={props.kind === "iso" ? ".iso" : ".qcow2,.img,.raw"}
            kept={[]}
            keptLabel=""
            allowUrl
            state={resolved()}
            onChange={(change) => setState((s) => void Object.assign(s, change))}
          />
        </div>
        <Show when={problem()?.message}>
          {(message) => (
            <ul class="messages">
              <li class="error">{message()}</li>
            </ul>
          )}
        </Show>
      </section>
      <footer>
        <button type="button" onClick={() => dialog?.close()}>
          <CancelIcon />
          Cancel
        </button>
        <button type="button" class="primary" disabled={problem() !== undefined} onClick={() => void run()}>
          <ImportFileIcon />
          Import
        </button>
      </footer>
    </dialog>
  );
}
