// macOS Notification Center style floating banner shown only while resuming/booting or on error.

import { AlertCircle, Loader2, RotateCcw } from "@lucide/solid";
import { Show } from "solid-js";

import { useRuntime } from "../runtime/machine.tsx";
import { MacAppIcon } from "./MacIcons.tsx";

export function BootBanner() {
  const rt = useRuntime();

  return (
    <Show when={rt.phase() !== "ready"}>
      <div class={["mac-notif", { error: rt.phase() === "error" }]} role="status">
        <MacAppIcon kind="terminal" size={34} />
        <div class="mac-notif-body">
          <div class="mac-notif-head">
            <strong>Tidemark Linux ({rt.archInfo().short})</strong>
            <Show when={rt.phase() !== "error"} fallback={<AlertCircle size={13} class="err-icon" />}>
              <Loader2 size={13} class="spin muted" />
            </Show>
          </div>
          <div class="mac-notif-msg">{rt.bootMessage()}</div>
          <Show when={rt.errorMessage()}>{(err) => <div class="mac-notif-err">{err()}</div>}</Show>
        </div>
        <Show when={rt.phase() === "error"}>
          <button type="button" class="mac-btn primary" onClick={() => void rt.restartMachine()}>
            <RotateCcw size={12} /> Retry
          </button>
        </Show>
      </div>
    </Show>
  );
}
