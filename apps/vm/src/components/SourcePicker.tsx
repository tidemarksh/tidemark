// Where an ISO, a cloud image or a disk image comes from, chosen inside the dialog that needs it:
// a file on this device (dropped or chosen), a URL, or one kept in the storage from
// before. The URL is checked as it is typed: a server that does not let web pages read its files is said at once,
// with the way around it.

import { For, Show, createSignal } from "solid-js";
import { checkUrl, checkUrlThroughRelay, type UrlCheck } from "@tidemarksh/sdk";
import { readRelaySettings } from "../store/relay.ts";
import { type ImageSummary } from "../store/store.ts";

import { formatBytes, formatDate } from "../format.ts";
import { ImportFileIcon } from "../icons.ts";
import { assetsBase } from "../wasm.ts";

export type SourceTab = "file" | "url" | "kept";

/** What the picker holds; each tab keeps its own, and the open tab is the choice. A tab or a kept image not picked yet
 *  (null) follows the kept images (`resolveSource`), which may arrive after the dialog opens. */
export interface SourceState {
  tab: SourceTab | null;
  file: File | null;
  url: string;
  /** the check of `url`: null while it is being checked (or before) */
  check: UrlCheck | null;
  keptId: string | null;
}

export type Source = { type: "file"; file: File } | { type: "url"; url: string } | { type: "kept"; id: string };

export function newSourceState(file: File | null = null): SourceState {
  return { tab: file === null ? null : "file", file, url: "", check: null, keptId: null };
}

/** The state with what was not picked yet filled in: the kept tab and the image kept last, when there are any. */
export function resolveSource(state: SourceState, kept: ImageSummary[]): SourceState & { tab: SourceTab } {
  const latest = [...kept].sort((a, b) => b.createdAt.localeCompare(a.createdAt))[0];
  const keptId = kept.some((image) => image.id === state.keptId) ? state.keptId : (latest?.id ?? null);
  return { ...state, tab: state.tab ?? (latest === undefined ? "file" : "kept"), keptId };
}

/** The choice, if the open tab holds one. */
export function chosenSource(state: SourceState): Source | null {
  if (state.tab === "file") return state.file === null ? null : { type: "file", file: state.file };
  if (state.tab === "url") return state.url.trim() === "" ? null : { type: "url", url: state.url.trim() };
  return state.keptId === null ? null : { type: "kept", id: state.keptId };
}

/** Why the choice cannot be used yet, if it cannot: a message for the dialog's list, or none when the picker already
 *  says why under the URL (the dialog still cannot create). */
export function sourceProblem(state: SourceState, what: string): { message: string | null } | undefined {
  if (state.tab === "file" && state.file === null) return { message: `Choose the ${what} file.` };
  if (state.tab === "kept" && state.keptId === null) return { message: `Choose the ${what}.` };
  if (state.tab === "url") {
    if (state.url.trim() === "") return { message: `Enter the ${what}'s URL.` };
    if (state.check === null || !state.check.ok) return { message: null };
  }
  return undefined;
}

function urlProblem(check: Exclude<UrlCheck, { ok: true }>): string {
  if (check.reason === "invalid") return "Enter a URL that starts with https:// or http://.";
  if (check.reason === "status") return `The server answered ${check.status}: there is no file at this URL.`;
  if (check.reason === "relay") return `Not through the relay either: ${check.message}`;
  return (
    "This server does not let web pages download its files (CORS), or cannot be reached. Set a relay (Network), " +
    "or download the file with your browser and drop it here."
  );
}

/** What the check found, for the line under the URL. */
function urlFound(check: Extract<UrlCheck, { ok: true }>, url: string): string {
  const size = check.sizeBytes === undefined ? "" : ` (${formatBytes(check.sizeBytes)})`;
  if (check.via !== "relay") return `This page can download ${check.name}${size}.`;
  const plain = url.trim().startsWith("http://") ? " Not HTTPS: the relay can read and change it." : "";
  return `${check.name}${size} will come through the relay (this server does not let web pages read it).${plain}`;
}

/** A name for the machine from the choice: the file's name, the URL's last part, or the kept image's name. */
export function sourceName(state: SourceState, kept: ImageSummary[]): string | undefined {
  const source = chosenSource(state);
  if (source === null) return undefined;
  if (source.type === "file") return source.file.name;
  if (source.type === "url") return state.check?.ok ? state.check.name : undefined;
  return kept.find((image) => image.id === source.id)?.name;
}

export function SourcePicker(props: {
  /** what is chosen, in words ("ISO", "cloud image", "disk image") */
  what: string;
  accept: string;
  kept: ImageSummary[];
  /** the kept tab's name ("Used before", "In storage") */
  keptLabel: string;
  allowUrl: boolean;
  state: SourceState;
  onChange: (change: Partial<SourceState>) => void;
}) {
  const [dragging, setDragging] = createSignal(false);
  let input: HTMLInputElement | undefined;
  let checking: { timer: ReturnType<typeof setTimeout>; stop: AbortController } | undefined;

  const typeUrl = (url: string) => {
    props.onChange({ url, check: null });
    if (checking !== undefined) {
      clearTimeout(checking.timer);
      checking.stop.abort();
    }
    if (url.trim() === "") return;
    const stop = new AbortController();
    const timer = setTimeout(() => {
      // the page itself first; when the server refuses it and a relay is set, the relay
      checkUrl(url.trim(), stop.signal)
        .then(async (check) => {
          const relay = readRelaySettings();
          if (check.ok || check.reason !== "refused" || relay === null) return check;
          return checkUrlThroughRelay(relay, url.trim(), assetsBase());
        })
        .then(
          (check) => {
            if (!stop.signal.aborted) props.onChange({ check });
          },
          () => {},
        );
    }, 500);
    checking = { timer, stop };
  };

  const tabs = () => [
    { id: "file" as const, label: "This device" },
    ...(props.allowUrl ? [{ id: "url" as const, label: "URL" }] : []),
    ...(props.kept.length > 0 ? [{ id: "kept" as const, label: `${props.keptLabel} (${props.kept.length})` }] : []),
  ];

  return (
    <div class="source-picker">
      <Show when={tabs().length > 1}>
        <div class="segmented" role="tablist">
          <For each={tabs()}>
            {(tab) => (
              <button
                type="button"
                role="tab"
                aria-selected={props.state.tab === tab.id ? "true" : "false"}
                class={{ selected: props.state.tab === tab.id }}
                onClick={() => props.onChange({ tab: tab.id })}
              >
                {tab.label}
              </button>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.state.tab === "file"}>
        <div
          class={["drop-zone", { dragging: dragging(), chosen: props.state.file !== null }]}
          onDragOver={(event) => {
            event.preventDefault();
            event.stopPropagation();
            setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={(event) => {
            event.preventDefault();
            event.stopPropagation();
            setDragging(false);
            const file = event.dataTransfer?.files[0];
            if (file !== undefined) props.onChange({ file });
          }}
        >
          <input
            type="file"
            accept={props.accept}
            hidden
            ref={(element) => (input = element)}
            onChange={(event) => {
              const file = event.currentTarget.files?.[0];
              if (file !== undefined) props.onChange({ file });
            }}
          />
          <Show
            when={props.state.file}
            fallback={
              <>
                <span>Drop the {props.what} file here, or</span>
                <button type="button" onClick={() => input?.click()}>
                  <ImportFileIcon />
                  Choose a file
                </button>
              </>
            }
          >
            {(file) => (
              <>
                <span class="drop-file">
                  <strong>{file().name}</strong>
                  <span class="hint">{formatBytes(file().size)}</span>
                </span>
                <button type="button" onClick={() => input?.click()}>
                  Choose another
                </button>
              </>
            )}
          </Show>
        </div>
      </Show>

      <Show when={props.state.tab === "url"}>
        <input
          type="url"
          class="source-url"
          placeholder="https://..."
          value={props.state.url}
          onInput={(event) => typeUrl(event.currentTarget.value)}
        />
        <Show when={props.state.url.trim() !== ""}>
          <span
            class={[
              "url-check",
              { ok: props.state.check?.ok === true, problem: props.state.check !== null && !props.state.check.ok },
            ]}
          >
            {props.state.check === null
              ? "Checking that the file can be downloaded..."
              : props.state.check.ok
                ? urlFound(props.state.check, props.state.url)
                : urlProblem(props.state.check)}
          </span>
        </Show>
      </Show>

      <Show when={props.state.tab === "kept"}>
        <div class="kept-list" role="radiogroup">
          <For each={props.kept} keyed={(image) => image.id}>
            {(image) => (
              <label class={["kept-item", { selected: props.state.keptId === image().id }]}>
                <input
                  type="radio"
                  name={`kept-${props.what}`}
                  checked={props.state.keptId === image().id}
                  onChange={() => props.onChange({ keptId: image().id })}
                />
                <span class="kept-name">{image().name}</span>
                <span class="hint">
                  {formatBytes(image().sizeBytes)}, added {formatDate(image().createdAt)}
                </span>
              </label>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}
