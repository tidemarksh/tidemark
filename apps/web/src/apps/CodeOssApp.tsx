import { Cpu, FolderOpen, Loader2 } from "@lucide/solid";
import { Match, Switch, createMemo } from "solid-js";

import { MacAppIcon } from "../components/MacIcons.tsx";
import { useRuntime } from "../runtime/machine.tsx";
import { type DesktopWindow, useWm } from "../wm/store.tsx";

export function CodeOssApp(props: { win: DesktopWindow }) {
  const rt = useRuntime();
  const wm = useWm();

  const canRunEditor = createMemo(() => {
    if (rt.phase() !== "ready") return false;
    return rt.services().codeOssInstalled || rt.archInfo().supportsCodeOss;
  });

  const frameSrc = createMemo(() => {
    const folder = props.win.payload?.path ?? "/home/dev/tutorial";
    return `/editor.html?folder=${encodeURIComponent(folder)}&gen=${rt.bootGeneration()}`;
  });

  return (
    <div class="mac-editor-app">
      <Switch>
        <Match when={rt.phase() !== "ready"}>
          <div class="mac-empty">
            <Loader2 size={22} class="spin muted" />
            <p>{rt.bootMessage()}</p>
          </div>
        </Match>

        <Match when={!canRunEditor()}>
          <div class="mac-empty">
            <MacAppIcon kind="editor" size={56} />
            <h3>Code OSS server is bundled on x86_64 &amp; aarch64</h3>
            <p>
              Currently running <strong>{rt.archInfo().short}</strong>. Switch to <strong>x86_64</strong> or{" "}
              <strong>aarch64</strong> to open Code OSS, or edit files directly in Files.
            </p>
            <div class="mac-btn-row">
              <button type="button" class="mac-btn primary" onClick={() => void rt.switchArch("x86_64")}>
                <Cpu size={13} /> Switch to x86_64
              </button>
              <button type="button" class="mac-btn" onClick={() => void rt.switchArch("aarch64")}>
                <Cpu size={13} /> Switch to aarch64
              </button>
              <button type="button" class="mac-btn" onClick={() => wm.openApp("files")}>
                <FolderOpen size={13} /> Open Files
              </button>
            </div>
          </div>
        </Match>

        <Match when={canRunEditor()}>
          <iframe class="mac-editor-iframe" title="Code OSS" allow="clipboard-read; clipboard-write" src={frameSrc()} />
        </Match>
      </Switch>
    </div>
  );
}
