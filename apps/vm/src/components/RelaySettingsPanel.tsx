// The relay this browser uses: its URL and, if it asks, a user name and password; a test that it answers. The relay
// (`tm-relay`, or any Wisp server) carries downloads from servers that do not let this page read their files, and,
// later, the guests' connections to the internet. It sees where they go; what goes over HTTPS stays unreadable to it.

import { Show, createSignal } from "solid-js";
import { testRelay } from "@tidemarksh/sdk";
import {
  DEFAULT_RELAY as defaultRelay,
  checkRelayUrl,
  readRelaySettings,
  type RelaySettings,
  writeRelaySettings,
} from "../store/relay.ts";

import { NetworkIcon, SaveIcon } from "../icons.ts";
import { assetsBase } from "../wasm.ts";

type Status = { kind: "idle" } | { kind: "testing" } | { kind: "ok" } | { kind: "failed"; why: string };

export function RelaySettingsPanel() {
  const saved = readRelaySettings();
  const [url, setUrl] = createSignal(saved?.url ?? "");
  const [user, setUser] = createSignal(saved?.user ?? "");
  const [password, setPassword] = createSignal(saved?.password ?? "");
  const [status, setStatus] = createSignal<Status>({ kind: "idle" });
  const [savedNow, setSavedNow] = createSignal(false);
  const check = () => (url().trim() === "" ? {} : checkRelayUrl(url()));
  const settings = (): RelaySettings => ({ url: url().trim(), user: user().trim(), password: password() });
  const edit = (apply: () => void) => {
    apply();
    setSavedNow(false);
    setStatus({ kind: "idle" });
  };
  const save = () => {
    writeRelaySettings(url().trim() === "" ? null : settings());
    setSavedNow(true);
  };
  const test = async () => {
    setStatus({ kind: "testing" });
    try {
      await testRelay(settings(), assetsBase());
      setStatus({ kind: "ok" });
    } catch (error) {
      setStatus({ kind: "failed", why: error instanceof Error ? error.message : String(error) });
    }
  };
  return (
    <div class="form relay-settings">
      <p class="hint">
        A relay takes the machines to the internet, and carries downloads from servers that do not let this page read
        their files (Debian's and Ubuntu's own, for example). It sees which servers are reached, not what goes over
        HTTPS.{" "}
        <Show when={defaultRelay}>
          {(url) => (
            <>
              This site's relay (<code>{url()}</code>) is used unless you set another.{" "}
            </>
          )}
        </Show>
        To run your own, see{" "}
        <a
          href="https://github.com/tidemarksh/tidemark/blob/main/docs/hosting/relay.md"
          target="_blank"
          rel="noreferrer"
        >
          Running a relay
        </a>
        .
      </p>
      <label class="field">
        <span>Relay URL</span>
        <input
          type="url"
          placeholder="ws://127.0.0.1:8765/"
          value={url()}
          onInput={(event) => edit(() => setUrl(event.currentTarget.value))}
        />
        <Show when={check().error ?? check().warning}>
          {(message) => <span class={check().error ? "hint error-text" : "hint warning-text"}>{message()}</span>}
        </Show>
      </label>
      <div class="field-row">
        <label class="field">
          <span>User name (if the relay asks)</span>
          <input
            value={user()}
            autocomplete="off"
            onInput={(event) => edit(() => setUser(event.currentTarget.value))}
          />
        </label>
        <label class="field">
          <span>Password</span>
          <input
            type="password"
            value={password()}
            autocomplete="new-password"
            onInput={(event) => edit(() => setPassword(event.currentTarget.value))}
          />
        </label>
      </div>
      <span class="hint field-note">Kept in this browser, for this site's tabs.</span>
      <div class="toolbar">
        <Show when={status().kind !== "idle"}>
          <span class={["hint", { "ok-text": status().kind === "ok", "error-text": status().kind === "failed" }]}>
            {(() => {
              const s = status();
              return s.kind === "testing"
                ? "Testing..."
                : s.kind === "ok"
                  ? "The relay answers."
                  : s.kind === "failed"
                    ? s.why
                    : "";
            })()}
          </span>
        </Show>
        <Show when={savedNow()}>
          <span class="hint">Saved.</span>
        </Show>
        <button
          type="button"
          disabled={url().trim() === "" || check().error !== undefined || status().kind === "testing"}
          onClick={() => void test()}
        >
          <NetworkIcon />
          Test
        </button>
        <button type="button" class="primary" disabled={check().error !== undefined} onClick={save}>
          <SaveIcon />
          Save
        </button>
      </div>
    </div>
  );
}
