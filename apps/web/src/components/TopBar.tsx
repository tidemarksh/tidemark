// Authentic 25px app-contextual macOS Menu Bar:
//  - Adapts menus dynamically to active application (Terminal: Shell/Edit/View/Window/Help; Finder: File/Edit/View/Go/Window/Help)
//  - Menu items directly drive real Terminal actions (New Tab, Profiles, Find, Clear, Zoom) & WM tiling/snap.

import { Check, Search, Wifi, WifiOff } from "@lucide/solid";
import { For, Show, createMemo, createSignal, onSettled } from "solid-js";

import { ARCH_LIST, type IsaArch, useRuntime } from "../runtime/machine.tsx";
import { APPS, LINUX_RECIPES } from "../wm/catalog.ts";
import { type TerminalProfileId, useWm } from "../wm/store.tsx";
import { ControlCenterGlyph, TidemarkMenuGlyph } from "./MacIcons.tsx";

type MenuName = "system" | "primary" | "edit" | "view" | "go" | "window" | "help" | "isa" | null;

const TERM_PROFILES: { id: TerminalProfileId; label: string }[] = [
  { id: "pro", label: "Pro (Translucent Dark)" },
  { id: "basic", label: "Basic (Light)" },
  { id: "homebrew", label: "Homebrew" },
  { id: "ocean", label: "Ocean" },
];

function formatMacClock(d: Date): string {
  const weekday = d.toLocaleDateString("en-US", { weekday: "short" });
  const month = d.toLocaleDateString("en-US", { month: "short" });
  const day = d.getDate();
  const time = d.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });
  return `${weekday} ${month} ${day}  ${time}`;
}

export function TopBar() {
  const rt = useRuntime();
  const wm = useWm();
  const [openMenu, setOpenMenu] = createSignal<MenuName>(null);
  const [clock, setClock] = createSignal(formatMacClock(new Date()));

  onSettled(() => {
    const id = window.setInterval(() => setClock(formatMacClock(new Date())), 15_000);
    const closeOnOutside = (e: MouseEvent) => {
      if (!(e.target instanceof Element) || !e.target.closest(".mac-menubar")) {
        setOpenMenu(null);
      }
    };
    window.addEventListener("pointerdown", closeOnOutside);
    return () => {
      clearInterval(id);
      window.removeEventListener("pointerdown", closeOnOutside);
    };
  });

  const activeWin = createMemo(() => wm.windows.find((item) => item.id === wm.activeId() && !item.minimized));
  const activeAppId = createMemo(() => activeWin()?.appId ?? "files");
  const activeAppName = createMemo(() => APPS[activeAppId()].title);
  const isTerminalActive = createMemo(() => activeAppId() === "terminal");

  const toggle = (name: MenuName) => {
    wm.setControlOpen(false);
    wm.setDesktopMenu(null);
    setOpenMenu((cur) => (cur === name ? null : name));
  };

  const hoverSwitch = (name: MenuName) => {
    if (openMenu() !== null) setOpenMenu(name);
  };

  const act = (fn: () => void) => {
    setOpenMenu(null);
    fn();
  };

  const pickArch = (id: IsaArch) => {
    setOpenMenu(null);
    if (id !== rt.arch()) void rt.switchArch(id);
  };

  return (
    <header class="mac-menubar" role="banner">
      <div class="mac-menubar-left">
        {/* Tidemark (Apple-menu position) */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger brand", { open: openMenu() === "system" }]}
            onClick={() => toggle("system")}
            onMouseEnter={() => hoverSwitch("system")}
            aria-label="Tidemark Menu"
          >
            <TidemarkMenuGlyph />
          </button>
          <Show when={openMenu() === "system"}>
            <div class="mac-dropdown" role="menu">
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("about"))}>
                About This Linux
              </button>
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("about"))}>
                Settings…
              </button>
              <div class="mac-drop-sep" />
              <div class="mac-drop-heading">Architecture (ISA)</div>
              <For each={ARCH_LIST} keyed={(a) => a.id}>
                {(item) => (
                  <button type="button" class="mac-drop-item" onClick={() => pickArch(item().id)}>
                    <span class="mac-drop-check">
                      <Show when={rt.arch() === item().id}>
                        <Check size={12} />
                      </Show>
                    </span>
                    <span>
                      {item().short} <span class="muted">({item().cpuModel})</span>
                    </span>
                  </button>
                )}
              </For>
              <div class="mac-drop-sep" />
              <Show
                when={rt.vmState() === "paused"}
                fallback={
                  <button
                    type="button"
                    class="mac-drop-item"
                    disabled={rt.vmState() !== "running"}
                    onClick={() => act(() => rt.pauseMachine())}
                  >
                    Pause Machine
                  </button>
                }
              >
                <button type="button" class="mac-drop-item" onClick={() => act(() => rt.resumeMachine())}>
                  Resume Machine
                </button>
              </Show>
              <button type="button" class="mac-drop-item" onClick={() => act(() => void rt.restartMachine())}>
                Restart Linux…
              </button>
              <div class="mac-drop-sep" />
              <a class="mac-drop-item" href="https://vm.tidemark.sh/" target="_blank" rel="noopener">
                Open VM Manager…
              </a>
            </div>
          </Show>
        </div>

        {/* Bold active application name */}
        <span class="mac-menu-appname">{activeAppName()}</span>

        {/* Contextual primary menu: Shell (Terminal) vs File (other apps) */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger", { open: openMenu() === "primary" }]}
            onClick={() => toggle("primary")}
            onMouseEnter={() => hoverSwitch("primary")}
          >
            {isTerminalActive() ? "Shell" : "File"}
          </button>
          <Show when={openMenu() === "primary"}>
            <div class="mac-dropdown" role="menu">
              <Show
                when={isTerminalActive()}
                fallback={
                  <>
                    <button
                      type="button"
                      class="mac-drop-item"
                      onClick={() => act(() => wm.openApp("terminal", { title: "dev — -bash", forceNew: true }))}
                    >
                      <span>New Terminal Window</span>
                      <span class="mac-drop-key">⌥N</span>
                    </button>
                    <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("files"))}>
                      <span>New Files Window</span>
                    </button>
                    <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("editor"))}>
                      <span>Open Code OSS</span>
                    </button>
                    <div class="mac-drop-sep" />
                    <button
                      type="button"
                      class="mac-drop-item"
                      disabled={!activeWin()}
                      onClick={() => act(() => activeWin() && wm.closeWindow(activeWin()!.id))}
                    >
                      <span>Close Window</span>
                    </button>
                  </>
                }
              >
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.openApp("terminal", { title: "dev — -bash", forceNew: true }))}
                >
                  <span>New Window</span>
                  <span class="mac-drop-key">⌥N</span>
                </button>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.dispatchTerminalCommand("new-tab"))}
                >
                  <span>New Tab</span>
                  <span class="mac-drop-key">⌥T</span>
                </button>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.dispatchTerminalCommand("close-tab"))}
                >
                  <span>Close Tab</span>
                </button>
                <div class="mac-drop-sep" />
                <div class="mac-drop-heading">Profile</div>
                <For each={TERM_PROFILES} keyed={(p) => p.id}>
                  {(p) => (
                    <button
                      type="button"
                      class="mac-drop-item"
                      onClick={() => act(() => wm.setTerminalProfile(p().id))}
                    >
                      <span class="mac-drop-check">
                        <Show when={wm.terminalProfile() === p().id}>
                          <Check size={12} />
                        </Show>
                      </span>
                      <span>{p().label}</span>
                    </button>
                  )}
                </For>
                <div class="mac-drop-sep" />
                <div class="mac-drop-heading">Run in New Tab</div>
                <For each={LINUX_RECIPES.slice(0, 4)} keyed={(r) => r.id}>
                  {(r) => (
                    <button
                      type="button"
                      class="mac-drop-item"
                      onClick={() =>
                        act(() =>
                          wm.openApp("terminal", {
                            title: r().title,
                            forceNew: true,
                            payload: { command: r().command },
                          }),
                        )
                      }
                    >
                      {r().title}
                    </button>
                  )}
                </For>
              </Show>
            </div>
          </Show>
        </div>

        {/* Edit Menu */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger", { open: openMenu() === "edit" }]}
            onClick={() => toggle("edit")}
            onMouseEnter={() => hoverSwitch("edit")}
          >
            Edit
          </button>
          <Show when={openMenu() === "edit"}>
            <div class="mac-dropdown" role="menu">
              <button
                type="button"
                class="mac-drop-item"
                disabled={!isTerminalActive()}
                onClick={() => act(() => wm.dispatchTerminalCommand("find"))}
              >
                <span>Find…</span>
                <span class="mac-drop-key">⌘F</span>
              </button>
              <button
                type="button"
                class="mac-drop-item"
                disabled={!isTerminalActive()}
                onClick={() => act(() => wm.dispatchTerminalCommand("clear"))}
              >
                <span>Clear to Start</span>
                <span class="mac-drop-key">⌘K</span>
              </button>
            </div>
          </Show>
        </div>

        {/* View Menu */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger", { open: openMenu() === "view" }]}
            onClick={() => toggle("view")}
            onMouseEnter={() => hoverSwitch("view")}
          >
            View
          </button>
          <Show when={openMenu() === "view"}>
            <div class="mac-dropdown" role="menu">
              <Show when={isTerminalActive()}>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.dispatchTerminalCommand("zoom-in"))}
                >
                  <span>Bigger</span>
                  <span class="mac-drop-key">⌘+</span>
                </button>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.dispatchTerminalCommand("zoom-out"))}
                >
                  <span>Smaller</span>
                  <span class="mac-drop-key">⌘-</span>
                </button>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.dispatchTerminalCommand("zoom-reset"))}
                >
                  <span>Actual Size</span>
                  <span class="mac-drop-key">⌘0</span>
                </button>
                <div class="mac-drop-sep" />
              </Show>
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.toggleTheme())}>
                <span>Switch to {wm.theme() === "dark" ? "Light" : "Dark"} Appearance</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.toggleLaunchpad())}>
                <span>Show Applications</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.toggleSpotlight())}>
                <span>Quick Search</span>
                <span class="mac-drop-key">⌥Space</span>
              </button>
            </div>
          </Show>
        </div>

        {/* Go Menu (shown for Finder / Desktop) */}
        <Show when={activeAppId() === "files"}>
          <div class="mac-menu-anchor">
            <button
              type="button"
              class={["mac-menu-trigger", { open: openMenu() === "go" }]}
              onClick={() => toggle("go")}
              onMouseEnter={() => hoverSwitch("go")}
            >
              Go
            </button>
            <Show when={openMenu() === "go"}>
              <div class="mac-dropdown" role="menu">
                <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("files"))}>
                  <span>Home (/home/dev)</span>
                </button>
                <button
                  type="button"
                  class="mac-drop-item"
                  onClick={() => act(() => wm.openApp("terminal", { title: "dev — -bash", forceNew: true }))}
                >
                  <span>Utilities · Terminal</span>
                </button>
                <button type="button" class="mac-drop-item" onClick={() => act(() => wm.openApp("monitor"))}>
                  <span>Utilities · System Monitor</span>
                </button>
              </div>
            </Show>
          </div>
        </Show>

        {/* Window Menu */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger", { open: openMenu() === "window" }]}
            onClick={() => toggle("window")}
            onMouseEnter={() => hoverSwitch("window")}
          >
            Window
          </button>
          <Show when={openMenu() === "window"}>
            <div class="mac-dropdown" role="menu">
              <button
                type="button"
                class="mac-drop-item"
                disabled={!activeWin()}
                onClick={() => act(() => activeWin() && wm.minimizeWindow(activeWin()!.id))}
              >
                <span>Minimize</span>
              </button>
              <button
                type="button"
                class="mac-drop-item"
                disabled={!activeWin()}
                onClick={() => act(() => activeWin() && wm.toggleMaximize(activeWin()!.id))}
              >
                <span>Zoom</span>
                <span class="mac-drop-key">⌥↑</span>
              </button>
              <div class="mac-drop-sep" />
              <button
                type="button"
                class="mac-drop-item"
                disabled={!activeWin()}
                onClick={() => act(() => activeWin() && wm.snapWindow(activeWin()!.id, "left"))}
              >
                <span>Tile Window to Left</span>
                <span class="mac-drop-key">⌥←</span>
              </button>
              <button
                type="button"
                class="mac-drop-item"
                disabled={!activeWin()}
                onClick={() => act(() => activeWin() && wm.snapWindow(activeWin()!.id, "right"))}
              >
                <span>Tile Window to Right</span>
                <span class="mac-drop-key">⌥→</span>
              </button>
              <button type="button" class="mac-drop-item" onClick={() => act(() => wm.cycleWindows())}>
                <span>Cycle Through Windows</span>
                <span class="mac-drop-key">⌥W</span>
              </button>
            </div>
          </Show>
        </div>

        {/* Help Menu */}
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-menu-trigger", { open: openMenu() === "help" }]}
            onClick={() => toggle("help")}
            onMouseEnter={() => hoverSwitch("help")}
          >
            Help
          </button>
          <Show when={openMenu() === "help"}>
            <div class="mac-dropdown" role="menu">
              <a
                class="mac-drop-item"
                href="https://github.com/tidemarksh/tidemark/blob/main/docs/sdk/README.md"
                target="_blank"
                rel="noopener"
              >
                Tidemark SDK Guide
              </a>
              <a
                class="mac-drop-item"
                href="https://github.com/tidemarksh/tidemark/blob/main/docs/performance.md"
                target="_blank"
                rel="noopener"
              >
                Benchmarks &amp; Performance
              </a>
              <a class="mac-drop-item" href="https://play.tidemark.sh/" target="_blank" rel="noopener">
                Classic Demos
              </a>
              <div class="mac-drop-sep" />
              <a class="mac-drop-item" href="https://github.com/tidemarksh/tidemark" target="_blank" rel="noopener">
                Tidemark on GitHub
              </a>
            </div>
          </Show>
        </div>
      </div>

      <div class="mac-menubar-right">
        <div class="mac-menu-anchor">
          <button
            type="button"
            class={["mac-status-item isa-status", { open: openMenu() === "isa" }]}
            onClick={() => toggle("isa")}
            title="Switch guest CPU architecture"
          >
            <span
              class={[
                "mac-status-dot",
                {
                  live: rt.phase() === "ready" && rt.vmState() === "running",
                  booting: rt.phase() === "fetching" || rt.phase() === "resuming" || rt.phase() === "booting",
                  paused: rt.vmState() === "paused",
                  error: rt.phase() === "error",
                },
              ]}
            />
            <span>{rt.archInfo().short}</span>
          </button>
          <Show when={openMenu() === "isa"}>
            <div class="mac-dropdown right" role="menu">
              <div class="mac-drop-heading">Linux CPU Architecture</div>
              <For each={ARCH_LIST} keyed={(a) => a.id}>
                {(item) => (
                  <button type="button" class="mac-drop-item" onClick={() => pickArch(item().id)}>
                    <span class="mac-drop-check">
                      <Show when={rt.arch() === item().id}>
                        <Check size={12} />
                      </Show>
                    </span>
                    <span>
                      {item().short} · <span class="muted">{item().cpuModel}</span>
                    </span>
                  </button>
                )}
              </For>
              <div class="mac-drop-sep" />
              <div class="mac-drop-note">
                {rt.phase() === "ready" && rt.bootElapsedMs() !== null
                  ? `Debian 13 · up in ${(rt.bootElapsedMs()! / 1000).toFixed(1)}s`
                  : rt.bootMessage()}
              </div>
            </div>
          </Show>
        </div>

        <span
          class="mac-status-icon"
          title={rt.relay()?.state === "connected" ? "Network relay connected" : "Network relay offline"}
        >
          <Show when={rt.relay()?.state === "connected"} fallback={<WifiOff size={14} opacity={0.55} />}>
            <Wifi size={14} />
          </Show>
        </span>

        <button
          type="button"
          class={["mac-status-item icon-only", { open: wm.spotlightOpen() }]}
          onClick={() => {
            setOpenMenu(null);
            wm.toggleSpotlight();
          }}
          title="Quick Search (⌥Space)"
        >
          <Search size={13.5} />
        </button>

        <button
          type="button"
          class={["mac-status-item icon-only", { open: wm.controlOpen() }]}
          onClick={() => {
            setOpenMenu(null);
            wm.toggleControl();
          }}
          title="Control Center"
        >
          <ControlCenterGlyph />
        </button>

        <span class="mac-clock">{clock()}</span>
      </div>
    </header>
  );
}
