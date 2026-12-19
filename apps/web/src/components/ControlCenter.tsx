// Authentic macOS Sequoia Control Center (bento modules + Display brightness slider + Fullscreen + ISA + Wallpaper).

import { Cpu, Maximize, Minimize, Moon, Pause, Play, RotateCcw, Sun, Terminal, Wifi } from "@lucide/solid";
import { For, Show, createSignal, onSettled } from "solid-js";

import wallpaperDark from "../assets/wallpaper-dark.jpg";
import wallpaperLight from "../assets/wallpaper-light.jpg";
import { ARCH_LIST, useRuntime } from "../runtime/machine.tsx";
import { useWm } from "../wm/store.tsx";

export function ControlCenter() {
  const wm = useWm();
  const rt = useRuntime();
  const [isFullscreen, setIsFullscreen] = createSignal(Boolean(document.fullscreenElement));

  onSettled(() => {
    const onDown = (e: MouseEvent) => {
      if (!wm.controlOpen()) return;
      if (!(e.target instanceof Element)) return;
      if (!e.target.closest(".mac-cc") && !e.target.closest(".mac-menubar-right")) {
        wm.setControlOpen(false);
      }
    };
    const onFs = () => setIsFullscreen(Boolean(document.fullscreenElement));
    window.addEventListener("pointerdown", onDown);
    document.addEventListener("fullscreenchange", onFs);
    return () => {
      window.removeEventListener("pointerdown", onDown);
      document.removeEventListener("fullscreenchange", onFs);
    };
  });

  const toggleFullscreen = () => {
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => {});
    } else {
      void document.documentElement.requestFullscreen().catch(() => {});
    }
  };

  return (
    <Show when={wm.controlOpen()}>
      <aside class="mac-cc" role="dialog" aria-label="Control Center">
        <div class="mac-cc-grid">
          <div class="mac-cc-module mac-cc-stack">
            <div class="mac-cc-row">
              <span class={["mac-cc-orb", { active: rt.relay()?.state === "connected" }]}>
                <Wifi size={14} />
              </span>
              <div class="mac-cc-row-text">
                <strong>Network Relay</strong>
                <span>{rt.relay()?.state === "connected" ? "Connected" : "Local only"}</span>
              </div>
            </div>
            <div class="mac-cc-row">
              <span class={["mac-cc-orb", { active: rt.phase() === "ready" }]}>
                <Cpu size={14} />
              </span>
              <div class="mac-cc-row-text">
                <strong>{rt.archInfo().short}</strong>
                <span>{rt.archInfo().cpuModel}</span>
              </div>
            </div>
            <div class="mac-cc-row">
              <span class={["mac-cc-orb", { active: rt.daemonAvailable() }]}>
                <Terminal size={14} />
              </span>
              <div class="mac-cc-row-text">
                <strong>Linux Guest</strong>
                <span>{rt.daemonAvailable() ? "agentd (C) · PTY" : rt.vmState()}</span>
              </div>
            </div>
          </div>

          <div class="mac-cc-col">
            <button type="button" class="mac-cc-module mac-cc-tile" onClick={() => wm.toggleTheme()}>
              <span class={["mac-cc-orb", { active: wm.theme() === "dark" }]}>
                <Show when={wm.theme() === "dark"} fallback={<Sun size={14} />}>
                  <Moon size={14} />
                </Show>
              </span>
              <div class="mac-cc-row-text">
                <strong>{wm.theme() === "dark" ? "Dark Mode" : "Light Mode"}</strong>
                <span>Appearance</span>
              </div>
            </button>

            <div class="mac-cc-mini-row">
              <Show
                when={rt.vmState() === "paused"}
                fallback={
                  <button
                    type="button"
                    class="mac-cc-module mac-cc-sq"
                    disabled={rt.vmState() !== "running"}
                    onClick={() => rt.pauseMachine()}
                  >
                    <Pause size={14} />
                    <span>Pause</span>
                  </button>
                }
              >
                <button type="button" class="mac-cc-module mac-cc-sq active" onClick={() => rt.resumeMachine()}>
                  <Play size={14} />
                  <span>Resume</span>
                </button>
              </Show>

              <button type="button" class="mac-cc-module mac-cc-sq" onClick={toggleFullscreen}>
                {isFullscreen() ? <Minimize size={14} /> : <Maximize size={14} />}
                <span>{isFullscreen() ? "Exit Full" : "Fullscreen"}</span>
              </button>
            </div>
          </div>
        </div>

        {/* Authentic macOS Display brightness slider */}
        <div class="mac-cc-module">
          <div class="mac-cc-label">Display</div>
          <div class="mac-slider-wrap">
            <Sun size={13} class="mac-slider-ico" />
            <input
              type="range"
              class="mac-slider"
              min={45}
              max={100}
              value={wm.brightness()}
              onInput={(e) => wm.setBrightness(Number(e.currentTarget.value))}
              aria-label="Display Brightness"
            />
          </div>
        </div>

        {/* ISA Switcher */}
        <div class="mac-cc-module">
          <div class="mac-cc-label-row">
            <span class="mac-cc-label">Guest Architecture (ISA)</span>
            <button
              type="button"
              class="mac-cc-restart"
              title="Restart Linux"
              onClick={() => {
                wm.setControlOpen(false);
                void rt.restartMachine();
              }}
            >
              <RotateCcw size={11} /> Restart
            </button>
          </div>
          <div class="mac-cc-seg">
            <For each={ARCH_LIST} keyed={(a) => a.id}>
              {(item) => (
                <button
                  type="button"
                  class={["mac-cc-seg-btn", { active: rt.arch() === item().id }]}
                  onClick={() => {
                    wm.setControlOpen(false);
                    if (item().id !== rt.arch()) void rt.switchArch(item().id);
                  }}
                >
                  {item().short}
                </button>
              )}
            </For>
          </div>
        </div>

        {/* Wallpaper selector */}
        <div class="mac-cc-module">
          <div class="mac-cc-label">Wallpaper</div>
          <div class="mac-cc-wallpapers">
            <button
              type="button"
              class={[
                "mac-wp-thumb",
                { active: wm.wallpaper() === "light" || (wm.wallpaper() === "auto" && wm.theme() === "light") },
              ]}
              onClick={() => {
                wm.setWallpaperMode("light");
                wm.setThemeMode("light");
              }}
            >
              <img src={wallpaperLight} alt="Day" />
              <span>Day</span>
            </button>
            <button
              type="button"
              class={[
                "mac-wp-thumb",
                { active: wm.wallpaper() === "dark" || (wm.wallpaper() === "auto" && wm.theme() === "dark") },
              ]}
              onClick={() => {
                wm.setWallpaperMode("dark");
                wm.setThemeMode("dark");
              }}
            >
              <img src={wallpaperDark} alt="Night" />
              <span>Night</span>
            </button>
          </div>
        </div>
      </aside>
    </Show>
  );
}
