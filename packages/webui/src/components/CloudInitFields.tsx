// The cloud-init settings of a machine (`design/cloudimage-ja.md` 3.4, 3.6): the user cloud-init makes, its password
// (hashed at once; only the hash is kept) and its SSH keys, and any of the seed's files written by the user, which go
// as they are instead (as Proxmox's `cicustom`). They reach the guest on a seed disk at every start, and cloud-init
// uses them at the machine's first boot.

import { For, Show, createSignal } from "solid-js";
import {
  CLOUD_INIT_FILES,
  type CloudInit,
  type CloudInitCustom,
  NO_CUSTOM_FILES,
  hashPassword,
} from "@tidemarksh/runtime";

import { CollapsedIcon, ExpandedIcon } from "../icons.ts";
import { WASM_URL } from "../wasm.ts";

export const NEW_CLOUD_INIT: CloudInit = {
  user: "user",
  passwordHash: null,
  sshKeys: [],
  custom: { ...NO_CUSTOM_FILES },
};

export function CloudInitFields(props: {
  value: CloudInit | null;
  /** the meta-data and user-data the fields make now */
  made: { userData: string; metaData: string } | null;
  onToggle: (on: boolean) => void;
  onEdit: (change: Partial<CloudInit>) => void;
  onFile: (key: keyof CloudInitCustom, text: string | null) => void;
}) {
  const [password, setPassword] = createSignal("");
  // (the files written by hand are folded away, unless some are written)
  const [ownFiles, setOwnFiles] = createSignal(
    props.value !== null && Object.values(props.value.custom).some((text) => text !== null),
  );
  const [hashing, setHashing] = createSignal(false);
  const setNewPassword = async () => {
    setHashing(true);
    try {
      props.onEdit({ passwordHash: await hashPassword(WASM_URL, password()) });
      setPassword("");
    } finally {
      setHashing(false);
    }
  };
  return (
    <fieldset class="field">
      <legend>Cloud-init</legend>
      <label>
        <input
          type="checkbox"
          checked={props.value !== null}
          onChange={(event) => props.onToggle(event.currentTarget.checked)}
        />
        Give cloud-init a user (on a seed disk)
      </label>
      <Show when={props.value}>
        {(ci) => (
          <div class="nested-fields">
            <label class="field">
              <span>User</span>
              <input
                value={ci().user}
                autocomplete="off"
                onInput={(event) => props.onEdit({ user: event.currentTarget.value })}
              />
            </label>
            <div class="field">
              <span>Password: {ci().passwordHash === null ? "none" : "set"}</span>
              <div class="control-row">
                <input
                  type="password"
                  value={password()}
                  autocomplete="new-password"
                  placeholder="A new password"
                  onInput={(event) => setPassword(event.currentTarget.value)}
                />
                <button type="button" disabled={password() === "" || hashing()} onClick={() => void setNewPassword()}>
                  Set
                </button>
                <button
                  type="button"
                  disabled={ci().passwordHash === null}
                  onClick={() => props.onEdit({ passwordHash: null })}
                >
                  Remove
                </button>
              </div>
            </div>
            <label class="field">
              <span>SSH public keys</span>
              <textarea
                rows={2}
                value={ci().sshKeys.join("\n")}
                placeholder="ssh-ed25519 AAAA... (one per line)"
                onInput={(event) =>
                  props.onEdit({
                    sshKeys: event.currentTarget.value
                      .split("\n")
                      .map((line) => line.trim())
                      .filter((line) => line !== ""),
                  })
                }
              />
            </label>
            <button
              type="button"
              class="disclosure"
              aria-expanded={ownFiles() ? "true" : "false"}
              onClick={() => setOwnFiles((open) => !open)}
            >
              {ownFiles() ? <ExpandedIcon /> : <CollapsedIcon />}
              Write the cloud-init files yourself
            </button>
            <Show when={ownFiles()}>
              <div class="nested-fields">
                <CloudInitFilesEditor
                  value={ci().custom}
                  made={props.made ?? { userData: "", metaData: "" }}
                  onChange={props.onFile}
                />
              </div>
            </Show>
            <p class="hint">
              cloud-init uses these at the machine's first boot only: a change later does not reach a machine that has
              booted.
            </p>
          </div>
        )}
      </Show>
    </fieldset>
  );
}

/**
 * The seed's files the user writes: each is made from the fields (user-data, meta-data) or not passed (network-config,
 * vendor-data) until the user chooses to write it; then it goes as written. Writing starts from what the fields make.
 */
export function CloudInitFilesEditor(props: {
  value: CloudInitCustom;
  made: { userData: string; metaData: string };
  onChange: (key: keyof CloudInitCustom, text: string | null) => void;
}) {
  const keys = Object.keys(CLOUD_INIT_FILES) as (keyof CloudInitCustom)[];
  const start = (key: keyof CloudInitCustom) =>
    key === "userData" ? props.made.userData : key === "metaData" ? props.made.metaData : "";
  return (
    <fieldset class="field">
      <legend>cloud-init files</legend>
      <For each={keys}>
        {(key) => (
          <div class="field">
            <label>
              <input
                type="checkbox"
                checked={props.value[key] !== null}
                onChange={(event) => props.onChange(key, event.currentTarget.checked ? start(key) : null)}
              />
              My own {CLOUD_INIT_FILES[key]}
              <span class="hint">
                {props.value[key] !== null
                  ? " (passed as written)"
                  : key === "userData" || key === "metaData"
                    ? " (made from the fields above)"
                    : " (not passed)"}
              </span>
            </label>
            <Show when={props.value[key] !== null}>
              <textarea
                rows={8}
                class="code"
                spellcheck={false}
                value={props.value[key] ?? ""}
                onInput={(event) => props.onChange(key, event.currentTarget.value)}
              />
            </Show>
          </div>
        )}
      </For>
    </fieldset>
  );
}
