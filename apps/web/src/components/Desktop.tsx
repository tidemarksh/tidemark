import { Check } from "@lucide/solid";
import { For, Match, Show, Switch, createMemo, onSettled } from "solid-js";

import wallpaperDark from "../assets/wallpaper-dark.jpg";
import wallpaperLight from "../assets/wallpaper-light.jpg";
import { AboutApp } from "../apps/AboutApp.tsx";
import { CodeOssApp } from "../apps/CodeOssApp.tsx";
import { FilesApp } from "../apps/FilesApp.tsx";
import { MonitorApp } from "../apps/MonitorApp.tsx";
import { PortsApp } from "../apps/PortsApp.tsx";
import { TerminalApp } from "../apps/TerminalApp.tsx";
import { ARCH_LIST, useRuntime } from "../runtime/machine.tsx";
import { useWm } from "../wm/store.tsx";
import { BootBanner } from "./BootBanner.tsx";
import { ControlCenter } from "./ControlCenter.tsx";
import { Dock } from "./Dock.tsx";
import { Launcher } from "./Launcher.tsx";
import { Launchpad } from "./Launchpad.tsx";
import { TopBar } from "./TopBar.tsx";
import { WindowFrame } from "./WindowFrame.tsx";

export function Desktop() {
  const wm = useWm();
  const rt = useRuntime();

  const activeWallpaper = createMemo(() => {
    const pref = wm.wallpaper();
    if (pref === "dark") return wallpaperDark;
    if (pref === "light") return wallpaperLight;
    return wm.theme() === "dark" ? wallpaperDark : wallpaperLight;
  });

  onSettled(() => {
    const dismissMenu = () => wm.setDesktopMenu(null);
    window.addEventListener("pointerdown", dismissMenu);
    return () => window.removeEventListener("pointerdown", dismissMenu);
  });

  const handleStagePointerDown = (e: PointerEvent) => {
    if (e.target === e.currentTarget) {
      wm.unfocusAll();
    }
  };

  const handleStageContextMenu = (e: MouseEvent) => {
    if (e.target !== e.currentTarget) return;
    e.preventDefault();
    const x = Math.min(e.clientX, window.innerWidth - 230);
    const y = Math.min(e.clientY, window.innerHeight - 280);
    wm.setDesktopMenu({ x, y });
  };

  return (
    <div class="mac-desktop" style={{ filter: wm.brightness() < 100 ? `brightness(${wm.brightness()}%)` : undefined }}>
      <div class="mac-wallpaper" style={{ "background-image": `url(${activeWallpaper()})` }} aria-hidden="true" />

      <TopBar />

      <main class="mac-stage" onPointerDown={handleStagePointerDown} onContextMenu={handleStageContextMenu}>
        <Show when={wm.snapPreview() !== "none"}>
          <div class={`mac-snap-preview snap-${wm.snapPreview()}`} aria-hidden="true" />
        </Show>

        <For each={wm.windows} keyed={(w) => w.id}>
          {(win) => (
            <WindowFrame win={win()}>
              <Switch>
                <Match when={win().appId === "terminal"}>
                  <TerminalApp win={win()} />
                </Match>
                <Match when={win().appId === "editor"}>
                  <CodeOssApp win={win()} />
                </Match>
                <Match when={win().appId === "files"}>
                  <FilesApp />
                </Match>
                <Match when={win().appId === "ports"}>
                  <PortsApp />
                </Match>
                <Match when={win().appId === "monitor"}>
                  <MonitorApp />
                </Match>
                <Match when={win().appId === "about"}>
                  <AboutApp />
                </Match>
              </Switch>
            </WindowFrame>
          )}
        </For>

        {/* Authentic PuruVJ/macos-web Desktop Right-Click Context Menu */}
        <Show when={wm.desktopMenu()}>
          {(pos) => (
            <div
              class="mac-dropdown mac-desktop-ctx"
              style={{ left: `${pos().x}px`, top: `${pos().y}px` }}
              onPointerDown={(e) => e.stopPropagation()}
            >
              <button
                type="button"
                class="mac-drop-item"
                onClick={() => wm.openApp("terminal", { title: "dev — -bash", forceNew: true })}
              >
                <span>New Terminal Window</span>
                <span class="mac-drop-key">⌥N</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => wm.openApp("files")}>
                <span>Open Files</span>
              </button>
              <div class="mac-drop-sep" />
              <button type="button" class="mac-drop-item" onClick={() => wm.toggleTheme()}>
                <span>Switch to {wm.theme() === "dark" ? "Light" : "Dark"} Appearance</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => wm.openApp("about")}>
                <span>Change Wallpaper…</span>
              </button>
              <div class="mac-drop-sep" />
              <div class="mac-drop-heading">Guest Architecture</div>
              <For each={ARCH_LIST} keyed={(a) => a.id}>
                {(a) => (
                  <button
                    type="button"
                    class="mac-drop-item"
                    onClick={() => {
                      wm.setDesktopMenu(null);
                      if (a().id !== rt.arch()) void rt.switchArch(a().id);
                    }}
                  >
                    <span class="mac-drop-check">
                      <Show when={rt.arch() === a().id}>
                        <Check size={12} />
                      </Show>
                    </span>
                    <span>
                      {a().short} ({a().cpuModel})
                    </span>
                  </button>
                )}
              </For>
              <div class="mac-drop-sep" />
              <button type="button" class="mac-drop-item" onClick={() => wm.toggleSpotlight()}>
                <span>Quick Search</span>
                <span class="mac-drop-key">⌥Space</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => wm.openApp("about")}>
                <span>About This Linux</span>
              </button>
            </div>
          )}
        </Show>

        <BootBanner />
      </main>

      <ControlCenter />
      <Launcher />
      <Launchpad />
      <Dock />
    </div>
  );
}
